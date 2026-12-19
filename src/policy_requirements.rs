use crate::config::OverviewConfig;
use crate::repository_overview::{StatusFacts, status_timeline};
use sqlx::{FromRow, PgConnection, postgres::PgArguments, query::Query};

// The kept requirements of a repository are the rows of the scope of `policy_scope.sql` that the
// evaluation of `policy_evaluation.sql` starts from: per required Rule Set every stage of every
// assignment that applies, whether the repository has check evidence, and the waiver of the bound
// policies that expires last. Which stage is in force is decided at read time from the stage dates.
// The statement is the `repositories` CTE of the selected repositories followed by
// `policy_members.sql` and that file, so that no second implementation of the scope exists.
// The state intervals of the same repositories follow from the stages just written, with the
// outcome of `policy_outcome.sql`: the forecasts from now on are deleted, and each dimension
// appends a row only where its outcome differs from the interval before it, at now for the present
// and as a forecast at each later date that changes it alone. The summary timeline of
// `policy_timeline.sql` is then replaced, dated by the Rule Set intervals. Intervals that have
// begun are never changed.

/// The repositories whose kept requirements a change recomputes.
pub enum Selection<'a> {
    Repository(&'a str),
    Repositories(&'a [String]),
    Owner {
        platform: &'a str,
        host: &'a str,
        owner: &'a str,
    },
    Named {
        platform: &'a str,
        host: &'a str,
        owner: &'a str,
        names: &'a [&'a str],
    },
    BoundTo {
        source: &'a str,
        path: &'a str,
        reference: &'a str,
    },
}

impl Selection<'_> {
    fn bind<'q>(
        &'q self,
        query: Query<'q, sqlx::Postgres, PgArguments>,
    ) -> Query<'q, sqlx::Postgres, PgArguments> {
        match self {
            Self::Repository(repository) => query.bind(repository),
            Self::Repositories(repositories) => query.bind(repositories),
            Self::Owner {
                platform,
                host,
                owner,
            } => query.bind(platform).bind(host).bind(owner),
            Self::Named {
                platform,
                host,
                owner,
                names,
            } => query.bind(platform).bind(host).bind(owner).bind(names),
            Self::BoundTo {
                source,
                path,
                reference,
            } => query.bind(source).bind(path).bind(reference),
        }
    }
}

macro_rules! repositories {
    ($predicate:expr) => {
        concat!(
            "select platform, host, owner, name, repository, archived, fork
             from repository_inventory where ",
            $predicate
        )
    };
}

macro_rules! keep_statement {
    ($predicate:expr) => {
        concat!(
            "with repositories as (",
            repositories!($predicate),
            "), ",
            include_str!("policy_members.sql"),
            ", ",
            include_str!("policy_scope.sql"),
            ", sets as (
                 select distinct repository, rule_set_source, rule_set_path, rule_set_id from scoped
             ), kept as (
                 insert into repository_policy_requirements
                     (repository, rule_set_source, rule_set_path, rule_set_id, evidenced)
                 select s.repository, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                        exists (
                            select 1 from repository_current_attestations as a
                            where a.repository = s.repository
                              and a.execution_points @> array['check'])
                 from sets as s
             ), waived as (
                 insert into repository_policy_waivers
                     (repository, rule_set_source, rule_set_path, rule_set_id, policy_source,
                      policy_path, policy_ref, policy_version, reason, expires)
                 select distinct on (s.repository, s.rule_set_source, s.rule_set_path, s.rule_set_id)
                        s.repository, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                        a.source, a.path, a.ref, a.version, w.reason, w.expires
                 from sets as s
                 join repositories as r on r.repository = s.repository
                 join active as a on (a.platform, a.host, a.owner) = (r.platform, r.host, r.owner)
                 join policy_waivers as w
                   on (w.source, w.path, w.ref, w.version_key)
                      = (a.source, a.path, a.ref, a.version_key)
                  and (w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id)
                      = (s.repository, s.rule_set_source, s.rule_set_path, s.rule_set_id)
                 order by s.repository, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                          w.expires desc, a.source, a.path, a.ref
             )
             insert into repository_policy_requirement_stages
                 (repository, rule_set_source, rule_set_path, rule_set_id, policy_source,
                  policy_path, policy_ref, policy_version, assignment, stage_date, minimum_version)
             select distinct s.repository, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                    s.source, s.path, s.ref, p.version, s.position, t.stage_date, t.minimum_version
             from scoped as s
             join policy_registrations as p
               on (p.source, p.path, p.ref, p.version_key) = (s.source, s.path, s.ref, s.version_key)
             join policy_assignment_stages as t
               on (t.source, t.path, t.ref, t.version_key, t.position)
                  = (s.source, s.path, s.ref, s.version_key, s.position)"
        )
    };
}

macro_rules! lock_statement {
    ($predicate:expr) => {
        concat!(
            "select pg_advisory_xact_lock(hashtextextended('policy/' || repository, 0))
             from (select repository from repository_inventory where ",
            $predicate,
            " order by repository) as locked"
        )
    };
}

macro_rules! delete_statement {
    ($predicate:expr) => {
        concat!(
            "delete from repository_policy_requirements
             where repository in (select repository from repository_inventory where ",
            $predicate,
            ")"
        )
    };
}

macro_rules! delete_summaries_statement {
    ($predicate:expr) => {
        concat!(
            "delete from repository_policy_summaries
             where repository in (select repository from repository_inventory where ",
            $predicate,
            ")"
        )
    };
}

// The summary of each date from which a repository's requirements change, from the outcome of
// `policy_outcome.sql`: the worst outcome in the order below, the Rule Sets that are not met and
// since when the failing, missing or outdated ones are unmet. It runs after the Rule Set intervals
// are recorded, so that each unmet Rule Set is dated by the newest of its intervals that has begun
// at the row's start, now for today's row and the start of its day in UTC for a later one, when that
// interval records its outcome. Without such an interval for one of them the date is unknown.
macro_rules! summarize_statement {
    ($predicate:expr) => {
        concat!(
            "with repositories as (select repository from repository_inventory where ",
            $predicate,
            "), ",
            include_str!("policy_timeline.sql"),
            ", ",
            include_str!("policy_outcome.sql"),
            ", dated as (
                 select e.*, o.rank, started.valid_from as started
                 from evaluated as e
                 join (values ('no_evidence', 1), ('missing', 2), ('outdated', 3), ('failing', 4),
                              ('waived', 5), ('met', 6))
                      as o(outcome, rank) on o.outcome = e.outcome
                 left join lateral (
                     select newest.valid_from
                     from (
                         select i.valid_from, i.outcome
                         from repository_state_intervals as i
                         where i.repository = e.repository
                           and i.dimension = 'rule_set'
                           and coalesce(i.rule_set_source, '') = e.rule_set_source
                           and coalesce(i.rule_set_path, '') = e.rule_set_path
                           and coalesce(i.rule_set_id, '') = e.rule_set_id
                           and i.valid_from <= case
                               when e.applies_from > (select day from today)
                               then e.applies_from::timestamp at time zone 'utc' else now() end
                         order by i.valid_from desc, i.id desc
                         limit 1
                     ) as newest
                     where newest.outcome = e.outcome
                 ) as started on e.outcome in ('failing', 'missing', 'outdated')
             )
             insert into repository_policy_summaries
                 (repository, applies_from, outcome, reasons, unmet_since)
             select e.repository, e.applies_from, (array_agg(e.outcome order by e.rank))[1],
                    coalesce(jsonb_agg(jsonb_build_object(
                        'set', jsonb_build_object('source', e.rule_set_source,
                                                  'path', e.rule_set_path, 'id', e.rule_set_id),
                        'outcome', e.outcome
                    ) || case when e.outcome = 'waived' then jsonb_build_object(
                        'reason', e.waiver_reason, 'expires', e.waiver_expires::text) else '{}' end
                    order by e.rank, e.rule_set_source, e.rule_set_path, e.rule_set_id)
                    filter (where e.outcome <> 'met'), '[]'::jsonb),
                    case when bool_and(e.started is not null)
                              filter (where e.outcome in ('failing', 'missing', 'outdated'))
                         then min(e.started) end
             from dated as e
             group by e.repository, e.applies_from"
        )
    };
}

macro_rules! delete_forecasts_statement {
    ($predicate:expr) => {
        concat!(
            "delete from repository_state_intervals
             where forecast and valid_from > now()
               and repository in (select repository from repository_inventory where ",
            $predicate,
            ")"
        )
    };
}

// The outcome of each Rule Set that was or is required at each date of the summary timeline, as
// `not_required` where no stage in force requires it, appended where it differs from the one before.
macro_rules! record_rule_sets_statement {
    ($predicate:expr) => {
        concat!(
            "with repositories as (select repository from repository_inventory where ",
            $predicate,
            "), ",
            include_str!("policy_timeline.sql"),
            ", ",
            include_str!("policy_outcome.sql"),
            ", ",
            include_str!("rule_set_intervals.sql")
        )
    };
}

// The inputs of the status of each repository, as the overview reads them.
macro_rules! status_facts_statement {
    ($predicate:expr) => {
        concat!(
            "select r.repository, now() as now, latest_check.overall as verdict,
                    head.commit_sha is not null as head, gap.first_uncovered_at,
                    coalesce(gap.observed_heads_since_evidence, 0) as observed_heads_since_evidence
             from (select * from repository_inventory where ",
            $predicate,
            ") as r
             left join lateral (
                 select c.overall
                 from repository_current_attestations as c
                 where c.repository = r.repository and c.execution_points @> array['check']
                 order by c.received_at desc, c.attestation_id desc
                 limit 1
             ) as latest_check on true
             left join repository_current_heads as head
               on (head.platform, head.host, head.owner, head.name) = (r.platform, r.host, r.owner, r.name)
             left join repository_current_observation_gaps as gap
               on (gap.platform, gap.host, gap.owner, gap.name) = (r.platform, r.host, r.owner, r.name)"
        )
    };
}

macro_rules! statements {
    ($predicate:expr) => {
        Statements {
            keep: [
                lock_statement!($predicate),
                delete_statement!($predicate),
                keep_statement!($predicate),
                delete_forecasts_statement!($predicate),
                record_rule_sets_statement!($predicate),
                delete_summaries_statement!($predicate),
                summarize_statement!($predicate),
            ],
            status_facts: status_facts_statement!($predicate),
        }
    };
}

struct Statements {
    keep: [&'static str; 7],
    status_facts: &'static str,
}

// The status timeline of each repository, in order, appended where it differs from the interval
// before it: the newest one that has begun for the first entry, the entry before for the others.
const RECORD_STATUS: &str = "
    with timeline as (
        select *
        from unnest($1::text[], $2::integer[], $3::timestamptz[], $4::text[], $5::integer[])
             as t(repository, position, valid_from, outcome, step)
    ), begun as (
        select distinct on (t.repository) t.repository, i.outcome, i.step
        from timeline as t
        join repository_state_intervals as i
          on i.repository = t.repository
         and i.dimension = 'status'
         and coalesce(i.rule_set_source, '') = ''
         and coalesce(i.rule_set_path, '') = ''
         and coalesce(i.rule_set_id, '') = ''
         and i.valid_from <= now()
        where t.position = 0
        order by t.repository, i.valid_from desc, i.id desc
    ), compared as (
        select t.*,
               case when t.position = 0 then b.outcome
                    else lag(t.outcome) over (partition by t.repository order by t.position) end
                   as previous_outcome,
               case when t.position = 0 then b.step
                    else lag(t.step) over (partition by t.repository order by t.position) end
                   as previous_step
        from timeline as t
        left join begun as b on b.repository = t.repository
    )
    insert into repository_state_intervals (repository, dimension, outcome, step, valid_from, forecast)
    select repository, 'status', outcome, step, valid_from, valid_from > now()
    from compared
    where (outcome, step) is distinct from (previous_outcome, previous_step)
    order by repository, position";

const REPOSITORY: Statements = statements!("repository = $1");
const REPOSITORIES: Statements = statements!("repository = any($1)");
const OWNER: Statements = statements!("(platform, host, owner) = ($1, $2, $3)");
const NAMED: Statements = statements!("(platform, host, owner) = ($1, $2, $3) and name = any($4)");
const BOUND_TO: Statements = statements!(
    "(platform, host, owner) in (
         select platform, host, owner from policy_binding_events
         where (source, path, ref) = ($1, $2, $3))"
);

/// Recomputes the kept requirements of the selected repositories from the current state and
/// records the changes of their status and of the outcomes of their required Rule Sets. It runs
/// in the transaction of the change, takes the lock of each repository in order, and sees what
/// another transaction that holds it committed before.
pub async fn keep(
    connection: &mut PgConnection,
    selection: &Selection<'_>,
    config: &OverviewConfig,
) -> Result<(), sqlx::Error> {
    let statements = match selection {
        Selection::Repository(_) => &REPOSITORY,
        Selection::Repositories(_) => &REPOSITORIES,
        Selection::Owner { .. } => &OWNER,
        Selection::Named { .. } => &NAMED,
        Selection::BoundTo { .. } => &BOUND_TO,
    };
    for &statement in &statements.keep {
        selection
            .bind(sqlx::query(statement))
            .execute(&mut *connection)
            .await?;
    }
    record_status(connection, selection, statements.status_facts, config).await
}

async fn record_status(
    connection: &mut PgConnection,
    selection: &Selection<'_>,
    status_facts: &'static str,
    config: &OverviewConfig,
) -> Result<(), sqlx::Error> {
    let rows = selection
        .bind(sqlx::query(status_facts))
        .fetch_all(&mut *connection)
        .await?;
    let (mut repositories, mut positions, mut valid_from, mut outcomes, mut steps) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for row in &rows {
        let facts = StatusFacts::from_row(row)?;
        for (position, change) in (0_i32..).zip(status_timeline(&facts, config)) {
            repositories.push(facts.repository.clone());
            positions.push(position);
            valid_from.push(change.valid_from);
            outcomes.push(change.outcome);
            steps.push(change.step);
        }
    }
    sqlx::query(RECORD_STATUS)
        .bind(repositories)
        .bind(positions)
        .bind(valid_from)
        .bind(outcomes)
        .bind(steps)
        .execute(connection)
        .await?;
    Ok(())
}
