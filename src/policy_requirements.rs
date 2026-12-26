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

/// The repositories whose kept requirements a change recomputes. Only the registered ones have any.
pub enum Selection<'a> {
    Repositories(&'a [i64]),
    Owner {
        platform: &'a str,
        host: &'a str,
        owner: &'a str,
    },
    BoundTo {
        repository: i64,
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
            Self::Repositories(repositories) => query.bind(repositories),
            Self::Owner {
                platform,
                host,
                owner,
            } => query.bind(platform).bind(host).bind(owner),
            Self::BoundTo {
                repository,
                path,
                reference,
            } => query.bind(repository).bind(path).bind(reference),
        }
    }
}

macro_rules! repositories {
    ($predicate:expr) => {
        concat!(
            "select platform, host, owner, repository_id,
             archived or gone_at is not null as archived, fork
             from repository_inventory where ",
            $predicate
        )
    };
}

// The release before this one finds the kept rows of a policy by the name it was bound under, so the
// name is still written, although `policy_state` identifies the policy.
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
                 select distinct repository_id, rule_set_source, rule_set_path, rule_set_id from scoped
             ), kept as (
                 insert into repository_policy_requirements
                     (repository_id, rule_set_source, rule_set_path, rule_set_id, evidenced)
                 select s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                        exists (
                            select 1 from repository_current_attestations as a
                            where a.repository_id = s.repository_id
                              and a.execution_points @> array['check'])
                 from sets as s
             ), waived as (
                 insert into repository_policy_waivers
                     (repository_id, rule_set_source, rule_set_path, rule_set_id, policy_source,
                      policy_path, policy_ref, policy_state, reason, expires)
                 select distinct on (s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id)
                        s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                        a.source, a.path, a.ref, a.state_id, w.reason, w.expires
                 from sets as s
                 join repositories as r on r.repository_id = s.repository_id
                 join active as a on (a.platform, a.host, a.owner) = (r.platform, r.host, r.owner)
                 join repository_names as named on named.repository_id = s.repository_id
                 join policy_state_waivers as w
                   on w.state_id = a.state_id
                  and (w.repository, w.rule_set_source, w.rule_set_path, w.rule_set_id)
                      = (named.name, s.rule_set_source, s.rule_set_path, s.rule_set_id)
                 order by s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                          w.expires desc, a.source, a.path, a.ref, a.state_id
             )
             insert into repository_policy_requirement_stages
                 (repository_id, rule_set_source, rule_set_path, rule_set_id, policy_source,
                  policy_path, policy_ref, policy_state, assignment, stage_date,
                  minimum_version)
             select distinct s.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id,
                    s.source, s.path, s.ref, s.state_id, s.position, t.stage_date,
                    t.minimum_version
             from scoped as s
             join policy_state_assignment_stages as t
               on (t.state_id, t.position) = (s.state_id, s.position)"
        )
    };
}

macro_rules! lock_statement {
    ($predicate:expr) => {
        concat!(
            "select pg_advisory_xact_lock(hashtextextended('policy/' || repository_id, 0))
             from (select repository_id from repository_inventory where ",
            $predicate,
            " order by repository_id) as locked"
        )
    };
}

macro_rules! delete_statement {
    ($predicate:expr) => {
        concat!(
            "delete from repository_policy_requirements
             where repository_id in (select repository_id from repository_inventory where ",
            $predicate,
            ")"
        )
    };
}

macro_rules! delete_summaries_statement {
    ($predicate:expr) => {
        concat!(
            "delete from repository_policy_summaries
             where repository_id in (select repository_id from repository_inventory where ",
            $predicate,
            ")"
        )
    };
}

// The summary of each date from which a repository's requirements change, from the outcome of
// `policy_outcome.sql`: the worst outcome in the order below, the Rule Sets that are not met and
// since when the failing, missing or outdated ones are unmet. It runs after the Rule Set intervals
// are recorded, so that each unmet Rule Set is dated by the newest of its intervals that has begun
// at the row's start, now for today's row and the start of its day for a later one, when that
// interval records its outcome. Without such an interval for one of them the date is unknown.
macro_rules! summarize_statement {
    ($predicate:expr) => {
        concat!(
            "with repositories as (select repository_id from repository_inventory where ",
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
                         where i.repository_id = e.repository_id
                           and i.dimension = 'rule_set'
                           and coalesce(i.rule_set_source, '') = e.rule_set_source
                           and coalesce(i.rule_set_path, '') = e.rule_set_path
                           and coalesce(i.rule_set_id, '') = e.rule_set_id
                           and i.valid_from <= case
                               when e.applies_from > (select day from today)
                               then (e.applies_from - interval '1 microsecond')::timestamptz
                                    + interval '1 microsecond'
                               else now() end
                         order by i.valid_from desc, i.id desc
                         limit 1
                     ) as newest
                     where newest.outcome = e.outcome
                 ) as started on e.outcome in ('failing', 'missing', 'outdated')
             )
             insert into repository_policy_summaries
                 (repository_id, applies_from, outcome, reasons, unmet_since)
             select e.repository_id, e.applies_from, (array_agg(e.outcome order by e.rank))[1],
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
             group by e.repository_id, e.applies_from"
        )
    };
}

macro_rules! delete_forecasts_statement {
    ($predicate:expr) => {
        concat!(
            "delete from repository_state_intervals
             where forecast and valid_from > now()
               and repository_id in (select repository_id from repository_inventory where ",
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
            "with repositories as (select repository_id from repository_inventory where ",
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
            "select r.repository_id, now() as now, latest_check.overall as verdict,
                    head.commit_sha is not null as head, gap.first_uncovered_at,
                    coalesce(gap.observed_heads_since_evidence, 0) as observed_heads_since_evidence
             from (select * from repository_inventory where ",
            $predicate,
            ") as r
             left join lateral (
                 select c.overall
                 from repository_current_attestations as c
                 where c.repository_id = r.repository_id and c.execution_points @> array['check']
                 order by c.received_at desc, c.attestation_id desc
                 limit 1
             ) as latest_check on true
             left join repository_current_heads as head
               on head.repository_id = r.repository_id
             left join repository_current_observation_gaps as gap
               on gap.repository_id = r.repository_id"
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
        from unnest($1::bigint[], $2::integer[], $3::timestamptz[], $4::text[], $5::integer[])
             as t(repository_id, position, valid_from, outcome, step)
    ), begun as (
        select distinct on (t.repository_id) t.repository_id, i.outcome, i.step
        from timeline as t
        join repository_state_intervals as i
          on i.repository_id = t.repository_id
         and i.dimension = 'status'
         and coalesce(i.rule_set_source, '') = ''
         and coalesce(i.rule_set_path, '') = ''
         and coalesce(i.rule_set_id, '') = ''
         and i.valid_from <= now()
        where t.position = 0
        order by t.repository_id, i.valid_from desc, i.id desc
    ), compared as (
        select t.*,
               case when t.position = 0 then b.outcome
                    else lag(t.outcome) over (partition by t.repository_id order by t.position) end
                   as previous_outcome,
               case when t.position = 0 then b.step
                    else lag(t.step) over (partition by t.repository_id order by t.position) end
                   as previous_step
        from timeline as t
        left join begun as b on b.repository_id = t.repository_id
    )
    insert into repository_state_intervals (repository_id, dimension, outcome, step, valid_from, forecast)
    select repository_id, 'status', outcome, step, valid_from, valid_from > now()
    from compared
    where (outcome, step) is distinct from (previous_outcome, previous_step)
    order by repository_id, position";

const REPOSITORIES: Statements = statements!("repository_id = any($1)");
const OWNER: Statements = statements!("(platform, host, owner) = ($1, $2, $3)");
const BOUND_TO: Statements = statements!(
    "(platform, host, owner) in (
         select platform, host, owner from policy_binding_events
         where (repository_id, path, ref) = ($1, $2, $3))"
);

/// The repositories of the owners that ever bound a policy of one of the given repositories.
pub(crate) async fn bound_to(
    connection: &mut PgConnection,
    policy_repositories: &[i64],
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "select repository_id from repository_inventory
         where (platform, host, owner) in (
             select platform, host, owner from policy_binding_events where repository_id = any($1))",
    )
    .bind(policy_repositories)
    .fetch_all(connection)
    .await
}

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
        Selection::Repositories(_) => &REPOSITORIES,
        Selection::Owner { .. } => &OWNER,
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
            repositories.push(facts.repository_id);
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
