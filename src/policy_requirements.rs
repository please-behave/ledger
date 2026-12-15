use anyhow::{Context, Result};
use sqlx::{PgConnection, PgPool, postgres::PgArguments, query::Query};

// The kept requirements of a repository are the rows of the scope of `policy_scope.sql` that the
// evaluation of `policy_evaluation.sql` starts from: per required Rule Set every stage of every
// assignment that applies, whether the repository has check evidence, and the waiver of the bound
// policies that expires last. Which stage is in force
// is decided at read time from the stage dates. The statement is the `repositories` CTE of the
// selected repositories followed by that file, so that no second implementation of the scope exists.
// The summary timeline of `policy_timeline.sql` is replaced by further statements from the stages
// just written, with the outcome of `policy_outcome.sql`.

const BATCH: i64 = 200;

/// The repositories whose kept requirements a change recomputes.
pub(crate) enum Selection<'a> {
    Repository(&'a str),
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
// `policy_outcome.sql`: the worst outcome in the order below and the Rule Sets that are not met.
macro_rules! summarize_statement {
    ($predicate:expr) => {
        concat!(
            "with repositories as (select repository from repository_inventory where ",
            $predicate,
            "), ",
            include_str!("policy_timeline.sql"),
            ", ",
            include_str!("policy_outcome.sql"),
            "
             insert into repository_policy_summaries (repository, applies_from, outcome, reasons)
             select e.repository, e.applies_from, (array_agg(e.outcome order by o.rank))[1],
                    coalesce(jsonb_agg(jsonb_build_object(
                        'set', jsonb_build_object('source', e.rule_set_source,
                                                  'path', e.rule_set_path, 'id', e.rule_set_id),
                        'outcome', e.outcome
                    ) || case when e.outcome = 'waived' then jsonb_build_object(
                        'reason', e.waiver_reason, 'expires', e.waiver_expires::text) else '{}' end
                    order by o.rank, e.rule_set_source, e.rule_set_path, e.rule_set_id)
                    filter (where e.outcome <> 'met'), '[]'::jsonb)
             from evaluated as e
             join (values ('no_evidence', 1), ('missing', 2), ('outdated', 3), ('failing', 4),
                          ('waived', 5), ('met', 6))
                  as o(outcome, rank) on o.outcome = e.outcome
             group by e.repository, e.applies_from"
        )
    };
}

macro_rules! statements {
    ($predicate:expr) => {
        [
            lock_statement!($predicate),
            delete_statement!($predicate),
            keep_statement!($predicate),
            delete_summaries_statement!($predicate),
            summarize_statement!($predicate),
        ]
    };
}

const REPOSITORY: [&str; 5] = statements!("repository = $1");
const OWNER: [&str; 5] = statements!("(platform, host, owner) = ($1, $2, $3)");
const NAMED: [&str; 5] = statements!("(platform, host, owner) = ($1, $2, $3) and name = any($4)");
const BOUND_TO: [&str; 5] = statements!(
    "(platform, host, owner) in (
         select platform, host, owner from policy_binding_events
         where (source, path, ref) = ($1, $2, $3))"
);
const BATCH_OF_REPOSITORIES: [&str; 5] = statements!(
    "(platform, host, owner, name) > ($1, $2, $3, $4)
     and (platform, host, owner, name) <= ($5, $6, $7, $8)"
);

/// Recomputes the kept requirements of the selected repositories from the current state. It runs
/// in the transaction of the change, takes the lock of each repository in order, and sees what
/// another transaction that holds it committed before.
pub(crate) async fn keep(
    connection: &mut PgConnection,
    selection: &Selection<'_>,
) -> Result<(), sqlx::Error> {
    let statements = match selection {
        Selection::Repository(_) => &REPOSITORY,
        Selection::Owner { .. } => &OWNER,
        Selection::Named { .. } => &NAMED,
        Selection::BoundTo { .. } => &BOUND_TO,
    };
    for &statement in statements {
        selection
            .bind(sqlx::query(statement))
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

type Key = (String, String, String, String);

/// Recomputes the kept requirements of every repository in the inventory, in batches of
/// repositories of one transaction each. Running it again, or while facts arrive, changes
/// nothing it should not, because each batch holds the lock of its repositories while it
/// replaces their rows. Returns the number of repositories it went through.
pub async fn backfill_policy_requirements(pool: &PgPool) -> Result<usize> {
    let mut after: Key = Default::default();
    let mut repositories = 0;
    loop {
        let batch: Vec<Key> = sqlx::query_as(
            "select platform, host, owner, name from repository_inventory
             where (platform, host, owner, name) > ($1, $2, $3, $4)
             order by platform, host, owner, name limit $5",
        )
        .bind(&after.0)
        .bind(&after.1)
        .bind(&after.2)
        .bind(&after.3)
        .bind(BATCH)
        .fetch_all(pool)
        .await
        .context("cannot read the repositories to backfill")?;
        let Some(last) = batch.last() else {
            return Ok(repositories);
        };
        let mut transaction = pool.begin().await?;
        let bounds = [
            &after.0, &after.1, &after.2, &after.3, &last.0, &last.1, &last.2, &last.3,
        ];
        for &statement in &BATCH_OF_REPOSITORIES {
            bounds
                .into_iter()
                .fold(sqlx::query(statement), sqlx::query::Query::bind)
                .execute(&mut *transaction)
                .await
                .context("cannot backfill the policy requirements")?;
        }
        transaction.commit().await?;
        repositories += batch.len();
        after = last.clone();
    }
}
