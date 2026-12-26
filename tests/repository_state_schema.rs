mod support {
    pub mod http_get_as;
    pub mod http_response;
    pub mod postgres;
}

use ledger::config::OverviewConfig;
use ledger::{backfill, http};
use serde_json::Value;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgRow;
use sqlx::{FromRow, PgPool};
use support::http_get_as::get_as;
use support::postgres::{Postgres, postgres};
use tokio::net::TcpListener;

const MIGRATIONS: Migrator = sqlx::migrate!();
/// The schema of release 3.11.0, which keys state by the name of a repository.
const PREVIOUS_RELEASE: i64 = 20_270_102_000_001;
const KEYED_BY_REPOSITORY: i64 = 20_270_103_000_000;

// `before` was renamed to `after` on 2026-12-10, `shop` was deleted and its name taken by another
// repository on 2026-12-10, `gone` was deleted, `listed` is known to the inventory alone and no
// collector has seen `unknown`. The background backfill of release 3.11.0 has not reached every
// record.
const REPOSITORIES: &str = "
    insert into repositories (name, platform, host, platform_id, named_at) values
        ('github.com/acme/after', 'github', 'github.com', 7, '2026-12-10 12:00Z'),
        ('github.com/acme/shop', 'github', 'github.com', 8, '2026-11-01 00:00Z'),
        ('github.com/acme/shop', 'github', 'github.com', 9, '2026-12-10 12:00Z'),
        ('github.com/acme/gone', 'github', 'github.com', 10, '2026-11-01 00:00Z');
    insert into repository_names (name, repository_id)
    select 'github.com/acme/' || n.name, r.id
    from (values ('before', 7), ('after', 7), ('shop', 9), ('gone', 10)) as n (name, number)
    join repositories as r on r.platform_id = n.number;
    insert into repository_inventory
        (platform, host, owner, name, sender, default_branch, archived, fork, first_seen_at,
         last_seen_at, gone_at, gone_sender, platform_id)
    values
        ('github', 'github.com', 'acme', 'before', 'collector', 'main', false, false,
         '2026-11-01 00:00Z', '2026-12-10 11:00Z', '2026-12-10 12:00Z', 'collector', 7),
        ('github', 'github.com', 'acme', 'after', 'collector', 'trunk', false, false,
         '2026-12-10 12:00Z', '2026-12-20 00:00Z', null, null, 7),
        ('github', 'github.com', 'acme', 'shop', 'collector', 'main', false, false,
         '2026-11-01 00:00Z', '2026-12-20 00:00Z', null, null, 9),
        ('github', 'github.com', 'acme', 'gone', 'collector', 'main', false, false,
         '2026-11-01 00:00Z', '2026-12-01 00:00Z', '2026-12-02 00:00Z', 'collector', 10),
        ('github', 'github.com', 'acme', 'listed', 'collector', 'main', false, false,
         '2026-11-01 00:00Z', '2026-12-20 00:00Z', null, null, 11);
    insert into repository_access (platform, host, owner, name, coverage, read_at)
    select platform, host, owner, name, 'all', case when name = 'before'
           then '2026-12-10 11:00Z'::timestamptz else now() end
    from repository_inventory;
    insert into repository_access_users
        (platform, host, owner, name, user_id, permission, administrator)
    select platform, host, owner, name, 1, 'pull', false from repository_inventory
    union all
    select platform, host, owner, name, 2, 'pull', false from repository_inventory
    where name = 'before';
    insert into owner_administrators (platform, host, owner, coverage, read_at)
    values ('github', 'github.com', 'acme', 'known', now());
    insert into owner_administrator_users (platform, host, owner, user_id)
    values ('github', 'github.com', 'acme', 5);
    insert into repository_properties (platform, host, owner, name, properties, since, coverage)
    values ('github', 'github.com', 'acme', 'before', '{\"tier\": \"old\"}', '2026-11-01 00:00Z', 'known'),
           ('github', 'github.com', 'acme', 'after', '{\"tier\": \"new\"}', '2026-12-10 12:00Z', 'known');";

const RECORDS: &str = "
    create temporary table checks (id uuid, name text, at timestamptz, commit_sha text);
    insert into checks values
        ('0192f0a0-0000-7000-8000-000000000001', 'before', '2026-12-01 10:00Z', repeat('a', 40)),
        ('0192f0a0-0000-7000-8000-000000000002', 'after', '2026-12-12 10:00Z', repeat('b', 40)),
        ('0192f0a0-0000-7000-8000-000000000003', 'shop', '2026-12-01 10:00Z', repeat('a', 40)),
        ('0192f0a0-0000-7000-8000-000000000004', 'shop', '2026-12-12 10:00Z', repeat('b', 40)),
        ('0192f0a0-0000-7000-8000-000000000005', 'gone', '2026-12-01 10:00Z', repeat('a', 40)),
        ('0192f0a0-0000-7000-8000-000000000006', 'unknown', '2026-12-01 10:00Z', repeat('a', 40));
    insert into attestations
        (id, sender, repository, commit_sha, execution_points, overall, schema_version, document,
         received_at)
    select id, 'ci', 'github.com/acme/' || name, commit_sha, array['check'], 'PASS', 1, '{}', at
    from checks;
    insert into attestation_results
        (attestation_id, position, rule_id, kind, status, rule_source, rule_path, rule_local_id,
         rule_version, rule_digest)
    select id, 0, 'lint', 'check', 'PASS', 'github.com/acme/rules', 'checks', 'lint', '1.0',
           'v1:sha256:' || repeat('0', 64) from checks;
    insert into repository_current_attestations
        (repository, execution_points, attestation_id, sender, commit_sha, overall, received_at)
    select distinct on (repository)
           repository, execution_points, id, sender, commit_sha, overall, received_at
    from attestations order by repository, received_at desc;
    insert into release_facts (repository, version, commit_sha, sender, auth_method, received_at)
    values ('github.com/acme/before', '1.0', repeat('a', 40), 'ci', 'api_key', '2026-12-01 11:00Z'),
           ('github.com/acme/after', '1.0', repeat('b', 40), 'ci', 'api_key', '2026-12-12 11:00Z'),
           ('github.com/acme/after', '2.0', repeat('b', 40), 'ci', 'api_key', '2026-12-12 12:00Z'),
           ('github.com/acme/before', '2.0', repeat('c', 40), 'ci', 'api_key', '2026-12-12 13:00Z');
    insert into repository_current_releases (repository, version, commit_sha, received_at)
    select distinct on (repository) repository, version, commit_sha, received_at
    from release_facts order by repository, received_at desc;
    insert into deployment_targets (owner, name) values ('ops', 'live');
    insert into deployment_events
        (sender, target_name, repository, version, auth_method, received_at)
    values ('ops', 'live', 'github.com/acme/before', '1.0', 'api_key', '2026-12-01 12:00Z'),
           ('ops', 'live', 'github.com/acme/after', '2.0', 'api_key', '2026-12-12 13:00Z');
    insert into repository_head_observations
        (platform, host, owner, name, sender, branch, commit_sha, committed_at, observed_at)
    values ('github', 'github.com', 'acme', 'before', 'collector', 'main', repeat('a', 40),
            '2026-12-01 09:00Z', '2026-12-01 09:30Z'),
           ('github', 'github.com', 'acme', 'after', 'collector', 'main', repeat('a', 40),
            '2026-12-01 09:00Z', '2026-12-10 12:00Z'),
           ('github', 'github.com', 'acme', 'after', 'collector', 'main', repeat('c', 40),
            '2026-12-13 09:00Z', '2026-12-13 09:30Z');
    insert into repository_monitoring_events
        (repository, event, mode, note, actor_id, actor_name, occurred_at)
    values ('github.com/acme/before', 'set', 'lenient', 'Migrating.', '5', 'Ada', '2026-12-02 00:00Z'),
           ('github.com/acme/shop', 'set', 'ignored', 'Closing.', '5', 'Ada', '2026-12-02 00:00Z');
    insert into repository_monitoring (repository, mode, note, set_by, set_by_name, set_at)
    select repository, mode, note, actor_id, actor_name, occurred_at from repository_monitoring_events;
    -- What the backfill of release 3.11.0 knew of the reused name, and had not reached yet.
    update attestations set repository_id = (select id from repositories where platform_id = 8)
    where repository = 'github.com/acme/shop' and received_at < '2026-12-10';
    update repository_monitoring_events
    set repository_id = (select id from repositories where platform_id = 8)
    where repository = 'github.com/acme/shop';
    update attestations set repository_id = null
    where repository in ('github.com/acme/before', 'github.com/acme/unknown');
    update deployment_events set repository_id = null;
    delete from repository_names where name = 'github.com/acme/unknown';
    delete from repositories where name = 'github.com/acme/unknown';";

const STATE: &str = "
    insert into repository_state_intervals
        (repository, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, valid_from)
    select 'github.com/acme/' || name, dimension, case dimension when 'rule_set' then 'rules' end,
           case dimension when 'rule_set' then 'sets' end, rule_set, outcome, at::timestamptz
    from (values
        ('before', 'status', null, 'current:PASS', '2026-12-01 10:00Z'),
        ('before', 'status', null, 'unknown', '2026-12-11 00:00Z'),
        ('before', 'rule_set', 'base', 'met', '2026-12-01 10:00Z'),
        ('before', 'rule_set', 'left', 'failing', '2026-12-01 10:00Z'),
        ('after', 'status', null, 'never_integrated', '2026-12-10 12:00Z'),
        ('after', 'status', null, 'current:PASS', '2026-12-12 10:00Z'),
        ('after', 'rule_set', 'base', 'no_evidence', '2026-12-10 12:00Z'),
        ('shop', 'status', null, 'current:FAIL', '2026-12-01 10:00Z'),
        ('shop', 'status', null, 'current:PASS', '2026-12-12 10:00Z')
    ) as i (name, dimension, rule_set, outcome, at);
    insert into repository_days
        (repository, day, state, met, failing, outdated, missing, no_evidence, waived, seen)
    select 'github.com/acme/' || name, day::date, 2, met, 0, 0, 0, 0, 0, 1
    from (values ('before', '2026-12-09', 1), ('before', '2026-12-10', 2), ('before', '2026-12-11', 3),
                 ('after', '2026-12-10', 4), ('after', '2026-12-11', 5),
                 ('shop', '2026-12-09', 6), ('shop', '2026-12-10', 7), ('shop', '2026-12-11', 8)
    ) as d (name, day, met);
    insert into repository_days_closed (last_day) values ('2026-12-11');
    insert into rule_result_days
        (repository, day, rule_source, rule_path, rule_local_id, rule_version, execution_point, runs,
         pass_count)
    select repository, received_at::date, 'github.com/acme/rules', 'checks', 'lint', '1.0', 'check', 1, 1
    from attestations;
    insert into rule_result_totals
        (repository, rule_source, rule_path, rule_local_id, rule_version, execution_point,
         first_run_at, last_run_at, runs)
    select repository, 'github.com/acme/rules', 'checks', 'lint', '1.0', 'check', min(received_at),
           max(received_at), count(*)
    from attestations group by repository;
    insert into commit_summaries (repository, commit_sha, first_check_at)
    select repository, commit_sha, received_at from attestations;
    insert into commit_summaries (repository, commit_sha, first_check_at)
    values ('github.com/acme/after', repeat('a', 40), '2026-12-12 09:00Z');
    insert into backfills (name, completed_at)
    values ('rule-result-aggregates', now()), ('commit-summaries', now()),
           ('repository-days', now()), ('repository-identities', now());";

const COMPUTED_STATE: &str = "
    insert into policy_states
        (source, path, ref, commit_sha, document, digest, sender, became_current)
    values ('github.com/acme/after', 'policy', 'main', repeat('a', 40), '{}', 'digest',
            'github.com/acme/after', true);
    insert into repository_policy_requirements
        (repository, rule_set_source, rule_set_path, rule_set_id, evidenced)
    select repository, 'rules', 'sets', 'base', true from repository_inventory;
    insert into repository_policy_requirement_stages
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, assignment, stage_date, minimum_version)
    select repository, 'rules', 'sets', 'base', 'github.com/acme/after', 'policy', 'main', 0, '2026-12-01',
           case name when 'before' then '1.0' else '2.0' end
    from repository_inventory;
    insert into repository_policy_waivers
        (repository, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, reason, expires)
    select repository, 'rules', 'sets', 'base', 'github.com/acme/after', 'policy', 'main', 'Waived ' || name,
           '2027-06-01'
    from repository_inventory;
    insert into repository_policy_summaries (repository, applies_from, outcome, reasons)
    select repository, '2026-12-01', case name when 'before' then 'met' else 'waived' end, '[]'
    from repository_inventory;
    insert into repository_current_rule_set_completeness
        (repository, rule_set_source, rule_set_path, rule_set_id, version, attestation_id,
         registered, complete)
    select repository, 'rules', 'sets', 'base', '1.0', attestation_id, true, true
    from repository_current_attestations;
    insert into commit_summary_runs (repository, commit_sha, execution_point, runs, runs_not_passed)
    select repository, repeat('a', 40), 'pre-push', 2, 1 from repository_inventory;
    insert into rule_set_versions_seen
        (repository, rule_set_source, rule_set_path, rule_set_id, version, first_seen_at,
         last_seen_at)
    select repository, 'rules', 'sets', 'base', '1.0', min(received_at), max(received_at)
    from attestations group by repository;";

async fn previous_release() -> (Postgres, PgPool) {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    (database, pool)
}

async fn filled_previous_release() -> (Postgres, PgPool) {
    let (database, pool) = previous_release().await;
    let mut connection = pool.acquire().await.expect("a connection");
    for (part, statements) in [
        ("repositories", REPOSITORIES),
        ("records", RECORDS),
        ("state", STATE),
        ("computed state", COMPUTED_STATE),
    ] {
        sqlx::raw_sql(statements)
            .execute(&mut *connection)
            .await
            .unwrap_or_else(|error| panic!("fill the {part}: {error}"));
    }
    drop(connection);
    (database, pool)
}

async fn all<Row>(pool: &PgPool, statement: &'static str) -> Vec<Row>
where
    Row: for<'row> FromRow<'row, PgRow> + Send + Unpin,
{
    sqlx::query_as(statement)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("{statement}: {error}"))
}

fn text(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(one, other)| ((*one).to_owned(), (*other).to_owned()))
        .collect()
}

/// The repositories by a label that tells those of one name apart.
const LABELED: &str = "create view labeled as
    select id as repository_id,
           split_part(name, '/', 3) || coalesce('#' || platform_id, '') as label from repositories";

async fn migrated() -> (Postgres, PgPool) {
    let (database, pool) = filled_previous_release().await;
    ledger::database::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(LABELED)
        .execute(&pool)
        .await
        .expect("label the repositories");
    (database, pool)
}

// @verifies REQ-0002, REQ-0187: migrate gives every record of the filled previous release its repository, also those without one yet, and registers what the inventory knows.
#[tokio::test]
async fn every_record_belongs_to_the_repository_that_held_its_name() {
    let (_database, pool) = migrated().await;

    let records: Vec<(String, String)> = all(
        &pool,
        "select split_part(repository, '/', 3) || ' ' || received_at::date, label
         from attestations join labeled using (repository_id) order by id",
    )
    .await;
    assert_eq!(
        records,
        text(&[
            ("before 2026-12-01", "after#7"),
            ("after 2026-12-12", "after#7"),
            ("shop 2026-12-01", "shop#8"),
            ("shop 2026-12-12", "shop#9"),
            ("gone 2026-12-01", "gone#10"),
            ("unknown 2026-12-01", "unknown"),
        ])
    );
    let names: Vec<(String, String)> = all(
        &pool,
        "select split_part(name, '/', 3), label
         from repository_names join labeled using (repository_id) order by name",
    )
    .await;
    assert_eq!(
        names,
        text(&[
            ("after", "after#7"),
            ("before", "after#7"),
            ("gone", "gone#10"),
            ("listed", "listed#11"),
            ("shop", "shop#9"),
            ("unknown", "unknown"),
        ])
    );
}

// @verifies REQ-0187: a renamed repository has one row of its current name, seen first under the former one, and a deleted one whose name was reused counts as deleted.
#[tokio::test]
async fn each_repository_has_one_inventory_row() {
    let (_database, pool) = migrated().await;

    let inventory: Vec<(String, String, String, bool)> = all(
        &pool,
        "select label, default_branch, first_seen_at::date::text, gone_at is not null
         from repository_inventory join labeled using (repository_id) order by label",
    )
    .await;
    assert_eq!(
        inventory,
        [
            ("after#7", "trunk", "2026-11-01", false),
            ("gone#10", "main", "2026-11-01", true),
            ("listed#11", "main", "2026-11-01", false),
            ("shop#8", "main", "2026-11-01", true),
            ("shop#9", "main", "2026-12-10", false),
        ]
        .map(|(label, branch, first, gone)| (
            label.to_owned(),
            branch.to_owned(),
            first.to_owned(),
            gone
        ))
    );
    let viewers: Vec<(String, String)> = all(
        &pool,
        "select label, string_agg(user_id::text, ',' order by user_id)
         from repository_access_users join labeled using (repository_id) group by label order by label",
    )
    .await;
    assert_eq!(
        viewers,
        text(&[
            ("after#7", "1"),
            ("gone#10", "1"),
            ("listed#11", "1"),
            ("shop#9", "1"),
        ]),
        "neither the viewers of a former name nor those of an earlier repository are carried over"
    );
    let properties: Vec<(String, String)> = all(
        &pool,
        "select label, properties ->> 'tier' from repository_properties join labeled using (repository_id)",
    )
    .await;
    assert_eq!(properties, text(&[("after#7", "new")]));
}

// @verifies REQ-0187: the history, the days and the monitoring setting of a renamed repository continue, and those of a reused name stay with the repository that held it at the time.
#[tokio::test]
async fn kept_state_that_cannot_be_computed_again_is_carried_over() {
    let (_database, pool) = migrated().await;

    let intervals: Vec<(String, String)> = all(
        &pool,
        "select label, concat_ws(' ', valid_from::date, rule_set_id, outcome)
         from repository_state_intervals join labeled using (repository_id)
         order by label, dimension desc, rule_set_id, valid_from, id",
    )
    .await;
    assert_eq!(
        intervals,
        text(&[
            ("after#7", "2026-12-01 current:PASS"),
            ("after#7", "2026-12-10 never_integrated"),
            ("after#7", "2026-12-12 current:PASS"),
            ("after#7", "2026-12-01 base met"),
            ("after#7", "2026-12-10 base no_evidence"),
            ("after#7", "2026-12-01 left failing"),
            ("after#7", "2026-12-10 left not_required"),
            ("shop#8", "2026-12-01 current:FAIL"),
            ("shop#9", "2026-12-12 current:PASS"),
        ])
    );
    let days: Vec<(String, String)> = all(
        &pool,
        "select label, day || ' ' || met
         from repository_days join labeled using (repository_id) order by label, day",
    )
    .await;
    assert_eq!(
        days,
        text(&[
            ("after#7", "2026-12-09 1"),
            ("after#7", "2026-12-10 4"),
            ("after#7", "2026-12-11 5"),
            ("shop#8", "2026-12-09 6"),
            ("shop#8", "2026-12-10 7"),
            ("shop#9", "2026-12-11 8"),
        ])
    );
    let monitoring: Vec<(String, String)> = all(
        &pool,
        "select label, mode from repository_monitoring join labeled using (repository_id) order by 1",
    )
    .await;
    assert_eq!(
        monitoring,
        text(&[("after#7", "lenient"), ("shop#8", "ignored")])
    );
}

// @verifies REQ-0187: the newest records of a renamed repository are those of all its names, and a release version is recorded once.
#[tokio::test]
async fn the_newest_records_are_those_of_all_names() {
    let (_database, pool) = migrated().await;

    let newest: Vec<(String, String)> = all(
        &pool,
        "select label, concat_ws(' ', left(a.commit_sha, 1), r.version, d.version,
                                 left(h.commit_sha, 1), g.observed_heads_since_evidence)
         from repository_current_attestations as a
         join labeled using (repository_id)
         left join repository_current_releases as r using (repository_id)
         left join repository_current_deployments as d using (repository_id)
         left join repository_current_heads as h using (repository_id)
         left join repository_current_observation_gaps as g using (repository_id)
         order by label",
    )
    .await;
    assert_eq!(
        newest,
        text(&[
            ("after#7", "b 2.0 2.0 c 1"),
            ("gone#10", "a"),
            ("shop#8", "a"),
            ("shop#9", "b"),
            ("unknown", "a"),
        ])
    );
    let releases: Vec<(String, String)> = all(
        &pool,
        "select version, left(commit_sha, 1) from release_facts order by version",
    )
    .await;
    assert_eq!(releases, text(&[("1.0", "a"), ("2.0", "b")]));
    let observed: Vec<(i64,)> =
        all(&pool, "select count(*) from repository_head_observations").await;
    assert_eq!(observed, [(2,)], "the rename observed no new head");
}

const COUNTS: &str = "
    select label, concat_ws(' ', (select sum(runs) from rule_result_days where repository_id = l.repository_id),
                            (select sum(runs) from rule_result_totals where repository_id = l.repository_id),
                            (select count(*) from commit_summaries where repository_id = l.repository_id))
    from labeled as l where label <> 'listed#11' order by label";

// @verifies REQ-0187: until the backfills run, a renamed repository keeps the policy state of its current name, the completeness of its newest check and the runs and Rule Set versions of all its names.
#[tokio::test]
async fn computed_state_is_carried_over_until_the_backfills_run() {
    let (_database, pool) = migrated().await;

    let policies: Vec<(String, String)> = all(
        &pool,
        "select label, concat_ws(' ', evidenced, minimum_version, reason, outcome)
         from repository_policy_requirements
         join repository_policy_requirement_stages
             using (repository_id, rule_set_source, rule_set_path, rule_set_id)
         join repository_policy_waivers
             using (repository_id, rule_set_source, rule_set_path, rule_set_id)
         join repository_policy_summaries using (repository_id)
         join labeled using (repository_id) order by label",
    )
    .await;
    assert_eq!(
        policies,
        text(&[
            ("after#7", "t 2.0 Waived after waived"),
            ("gone#10", "t 2.0 Waived gone waived"),
            ("listed#11", "t 2.0 Waived listed waived"),
        ])
    );
    let completeness: Vec<(String, String)> = all(
        &pool,
        "select label, right(attestation_id::text, 1)
         from repository_current_rule_set_completeness join labeled using (repository_id)
         order by label",
    )
    .await;
    assert_eq!(
        completeness,
        text(&[
            ("after#7", "2"),
            ("gone#10", "5"),
            ("shop#9", "4"),
            ("unknown", "6"),
        ])
    );
    let runs: Vec<(String, String)> = all(
        &pool,
        "select label, runs || ' ' || runs_not_passed
         from commit_summary_runs join labeled using (repository_id) order by label",
    )
    .await;
    assert_eq!(
        runs,
        text(&[("after#7", "4 2"), ("gone#10", "2 1"), ("listed#11", "2 1")])
    );
    let versions: Vec<(String, String)> = all(
        &pool,
        "select label, concat_ws(' ', first_seen_at::date, last_seen_at::date)
         from rule_set_versions_seen join labeled using (repository_id) order by label",
    )
    .await;
    assert_eq!(
        versions,
        text(&[
            ("after#7", "2026-12-01 2026-12-12"),
            ("gone#10", "2026-12-01 2026-12-01"),
            ("unknown", "2026-12-01 2026-12-01"),
        ])
    );
}

// @verifies REQ-0187, REQ-0126: the counts of all names of a repository add up before the backfills run, and afterwards every repository has the counts of its own records, nothing twice.
#[tokio::test]
async fn nothing_is_counted_twice() {
    let (_database, pool) = migrated().await;

    let carried: Vec<(String, String)> = all(&pool, COUNTS).await;
    assert_eq!(
        carried,
        text(&[
            ("after#7", "2 2 2"),
            ("gone#10", "1 1 1"),
            ("shop#8", "0"),
            ("shop#9", "0"),
            ("unknown", "1 1 1"),
        ]),
        "what a reused name counted waits for the backfill"
    );

    assert!(
        backfill::run_pending(&pool, &OverviewConfig::default())
            .await
            .expect("run the backfills")
    );
    let counted: Vec<(String, String)> = all(&pool, COUNTS).await;
    assert_eq!(
        counted,
        text(&[
            ("after#7", "2 2 2"),
            ("gone#10", "1 1 1"),
            ("shop#8", "1 1 1"),
            ("shop#9", "1 1 1"),
            ("unknown", "1 1 1"),
        ])
    );
    let first_check: Vec<(String, String)> = all(
        &pool,
        "select left(commit_sha, 1), first_check_at::date::text
         from commit_summaries join labeled using (repository_id)
         where label = 'after#7' order by 1",
    )
    .await;
    assert_eq!(
        first_check,
        text(&[("a", "2026-12-01"), ("b", "2026-12-12")])
    );
}

// @verifies REQ-0187, REQ-0080: after the migration each viewer reads what they may see and nothing of an earlier repository of the same name.
#[tokio::test(flavor = "multi_thread")]
async fn the_reads_answer_from_the_migrated_state() {
    let (_database, pool) = migrated().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool.clone()));
    let names = |viewer: i64, path: &'static str| async move {
        let (status, body) = tokio::task::spawn_blocking(move || {
            get_as(address, path, &[("X-Viewer-Id", &viewer.to_string())])
        })
        .await
        .expect("the request finishes");
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).expect("a JSON body");
        body.get("repositories")
            .unwrap_or(&body)
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| {
                let name = entry["repository"].as_str().expect("a repository");
                name.trim_start_matches("github.com/acme/").to_owned()
            })
            .collect::<Vec<_>>()
    };

    let overview = "/v1/repositories/overview";
    assert_eq!(names(1, overview).await, ["after", "listed", "shop"]);
    assert_eq!(names(2, overview).await, Vec::<String>::new());
    assert_eq!(
        names(5, "/v1/repositories/overview?include_deleted=true").await,
        ["gone", "shop"]
    );
    assert_eq!(
        names(1, "/v1/attestations?repository=github.com%2Facme%2Fbefore").await,
        ["after", "after"]
    );
    assert_eq!(
        names(1, "/v1/attestations?repository=github.com%2Facme%2Fshop").await,
        ["shop"]
    );
}

// @verifies REQ-0002: a migration that fails leaves the schema and the data of the previous release.
#[tokio::test]
async fn a_failed_migration_leaves_the_previous_release_intact() {
    let (_database, pool) = filled_previous_release().await;
    sqlx::raw_sql("create view days_reader as select * from repository_days")
        .execute(&pool)
        .await
        .expect("make the migration fail");

    ledger::database::migrate(&pool)
        .await
        .expect_err("a table in use is not dropped");

    let kept: Vec<(i64, i64)> = all(
        &pool,
        "select (select count(*) from repository_days where repository = 'github.com/acme/before'),
                (select count(*) from repository_inventory where name in ('before', 'after'))",
    )
    .await;
    assert_eq!(kept, [(3, 2)]);
    sqlx::raw_sql("drop view days_reader")
        .execute(&pool)
        .await
        .expect("remove the obstacle");
    ledger::database::migrate(&pool)
        .await
        .expect("migrate again");
}

// @verifies REQ-0002: the migration keeps every check and column that does not name a repository.
#[tokio::test]
async fn the_tables_keep_their_checks_and_columns() {
    const CHECKS: &str = "
        select conrelid::regclass::text, pg_get_constraintdef(oid) from pg_constraint
        where contype = 'c' and connamespace = 'public'::regnamespace";
    const COLUMNS: &str = "
        select attrelid::regclass::text, attname || ' ' || format_type(atttypid, atttypmod)
               || case when attnotnull then ' not null' else '' end
        from pg_attribute join pg_class on pg_class.oid = attrelid
        where relkind = 'r' and relnamespace = 'public'::regnamespace and attnum > 0
          and not attisdropped";
    let (_database, pool) = previous_release().await;
    let mut checks: Vec<(String, String)> = all(&pool, CHECKS).await;
    let mut columns: Vec<(String, String)> = all(&pool, COLUMNS).await;
    MIGRATIONS
        .run_to(KEYED_BY_REPOSITORY, &pool)
        .await
        .expect("migrate");
    let kept_checks: Vec<(String, String)> = all(&pool, CHECKS).await;
    let kept_columns: Vec<(String, String)> = all(&pool, COLUMNS).await;

    checks.retain(|check| !kept_checks.contains(check));
    columns.retain(|column| !kept_columns.contains(column));
    let identity = [
        "platform",
        "host",
        "owner",
        "name",
        "repository",
        "repository_id",
    ];
    checks.retain(|(_, definition)| {
        !identity.iter().any(|column| {
            [
                format!("({column} "),
                format!("{column}))"),
                format!("({column})"),
            ]
            .iter()
            .any(|named| definition.contains(named))
        })
    });
    columns.retain(|(_, definition)| {
        !identity
            .iter()
            .any(|column| definition.split(' ').next() == Some(*column))
    });
    columns.sort();
    assert_eq!(checks, []);
    assert_eq!(
        columns,
        text(&[
            ("backfills", "resume_after text not null"),
            ("repository_inventory", "platform_id bigint"),
        ])
    );
}
