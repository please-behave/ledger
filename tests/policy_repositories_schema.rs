mod support {
    pub mod postgres;
}

use sqlx::migrate::Migrator;
use sqlx::{AssertSqlSafe, PgPool};
use support::postgres::{Postgres, postgres};

const MIGRATIONS: Migrator = sqlx::migrate!();
const PREVIOUS_RELEASE: i64 = 20_270_103_000_000;
const EXPANDED: i64 = 20_270_104_000_006;
const COMBINED: i64 = 20_270_105_000_000;

// `before` was renamed to `after` on 2026-12-10. On the same day `shop` was deleted, and `moved`
// renamed to `elsewhere`, and other repositories took their names. No collector has seen `unknown`.
const REPOSITORIES: &str = "
    insert into repositories (name, platform, host, platform_id, named_at) values
        ('github.com/acme/after', 'github', 'github.com', 7, '2026-12-10 12:00Z'),
        ('github.com/acme/shop', 'github', 'github.com', 8, '2026-11-01 00:00Z'),
        ('github.com/acme/shop', 'github', 'github.com', 9, '2026-12-10 12:00Z'),
        ('github.com/acme/elsewhere', 'github', 'github.com', 10, '2026-12-10 12:00Z'),
        ('github.com/acme/moved', 'github', 'github.com', 11, '2026-12-10 12:00Z');
    insert into repository_names (name, repository_id)
    select 'github.com/acme/' || n.name, r.id
    from (values ('before', 7), ('after', 7), ('shop', 9), ('elsewhere', 10), ('moved', 11))
             as n (name, number)
    join repositories as r on r.platform_id = n.number;
    insert into repository_head_observations
        (platform, host, owner, name, sender, branch, commit_sha, committed_at, observed_at,
         repository_id)
    select 'github', 'github.com', 'acme', 'moved', 'collector', 'main', repeat('a', 40),
           '2026-11-01 00:00Z', '2026-11-01 00:00Z', id
    from repositories where platform_id = 10";
const RECEIVED: &str = "
    ('github.com/acme/before', '2026-12-01'), ('github.com/acme/after', '2026-12-12'),
    ('github.com/acme/shop', '2026-12-01'), ('github.com/acme/shop', '2026-12-12'),
    ('github.com/acme/moved', '2026-12-01'), ('github.com/acme/moved', '2026-12-12'),
    ('GitHub.com/Acme/Unknown', '2026-12-01')";
// A state and a binding of each received source, as the release before writes them.
const POLICIES: &str = "
    insert into policy_states
        (source, path, ref, commit_sha, document, digest, sender, became_current, registered_at)
    select source, '.', 'refs/heads/main', repeat('a', 40), '{}', 'digest', source, true,
           at::timestamptz
    from (values {received}) as received (source, at) order by at, source;
    insert into policy_binding_events
        (platform, host, owner, source, path, ref, event, actor_id, actor_name, occurred_at)
    select 'github', 'github.com', 'acme', source, '.', 'refs/heads/main', 'bound', 5, 'Ada',
           at::timestamptz
    from (values {received}) as received (source, at) order by at, source";
// What the release before keeps for a repository, one stage from before it kept the state.
const KEPT: &str = "
    delete from repository_policy_requirements;
    insert into repository_policy_requirements
        (repository_id, rule_set_source, rule_set_path, rule_set_id, evidenced)
    select id, 'github.com/sets', 'sets', 'base', true from repositories where platform_id = 7;
    insert into repository_policy_requirement_stages
        (repository_id, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_state, assignment, stage_date, minimum_version)
    select r.id, 'github.com/sets', 'sets', 'base', p.source, p.path, p.ref,
           case when p.source like '%after' then p.id end, 0, '2026-12-14', '2.1'
    from policy_states as p, repositories as r
    where r.platform_id = 7
      and lower(p.source) in ('github.com/acme/before', 'github.com/acme/after');
    insert into repository_policy_waivers
        (repository_id, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
         policy_ref, policy_state, reason, expires)
    select r.id, 'github.com/sets', 'sets', 'base', p.source, p.path, p.ref, p.id, 'Fork.',
           '2027-01-01'
    from policy_states as p, repositories as r
    where r.platform_id = 7 and p.source = 'github.com/acme/after'";

async fn execute(pool: &PgPool, statements: &str) {
    sqlx::raw_sql(AssertSqlSafe(statements.to_owned()))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{statements}: {error}"));
}

/// The filled schema of the release before.
async fn previous_release() -> (Postgres, PgPool) {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    execute(&pool, REPOSITORIES).await;
    execute(&pool, &POLICIES.replace("{received}", RECEIVED)).await;
    execute(&pool, KEPT).await;
    (database, pool)
}

/// The name each row was received with, its day and the number of its repository.
async fn owners(pool: &PgPool, table: &str, time: &str) -> Vec<(String, String, Option<i64>)> {
    sqlx::query_as(AssertSqlSafe(format!(
        "select split_part(p.source, '/', 3), to_char(p.{time}, 'DD'), r.platform_id
         from {table} as p join repositories as r on r.id = p.repository_id
         order by p.id"
    )))
    .fetch_all(pool)
    .await
    .expect("read the repositories")
}

// @verifies REQ-0002, REQ-0187: migrate gives each stored policy state and binding event the repository that held its name then, also after a rename or a reuse of the name.
#[tokio::test]
async fn the_expansion_identifies_the_repositories_of_policies() {
    let (_database, pool) = previous_release().await;

    MIGRATIONS.run_to(EXPANDED, &pool).await.expect("expand");

    let expected = [
        ("Unknown", "01", None),
        ("before", "01", Some(7)),
        ("moved", "01", Some(10)),
        ("shop", "01", Some(8)),
        ("after", "12", Some(7)),
        ("moved", "12", Some(11)),
        ("shop", "12", Some(9)),
    ]
    .map(|(name, day, number)| (name.to_owned(), day.to_owned(), number));
    let mut states = owners(&pool, "policy_states", "registered_at").await;
    let mut events = owners(&pool, "policy_binding_events", "occurred_at").await;
    states.sort_by(|one, other| (&one.1, &one.0).cmp(&(&other.1, &other.0)));
    events.sort_by(|one, other| (&one.1, &one.0).cmp(&(&other.1, &other.0)));
    assert_eq!(states, expected);
    assert_eq!(events, expected);
    let unknown: String = sqlx::query_scalar(
        "select repository_name(repository_id) from policy_states where source like '%Unknown'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the name");
    assert_eq!(unknown, "github.com/acme/unknown");
    let stages_without_state: i64 = sqlx::query_scalar(
        "select count(*) from repository_policy_requirement_stages as s
         left join policy_states as p
           on (p.id, p.source) = (s.policy_state, s.policy_source)
         where p.id is null",
    )
    .fetch_one(&pool)
    .await
    .expect("read the kept stages");
    assert_eq!(stages_without_state, 0);
}

// @verifies REQ-0002, REQ-0187, REQ-0188: the previous release keeps writing policies, bindings and kept rows on the expanded schema, and merging a repository there takes its policies along.
#[tokio::test]
async fn the_expansion_keeps_the_previous_release_working() {
    let (_database, pool) = previous_release().await;
    MIGRATIONS.run_to(EXPANDED, &pool).await.expect("expand");

    execute(
        &pool,
        "delete from repository_policy_requirements;
         delete from policy_states;
         delete from policy_binding_events",
    )
    .await;
    let received = "('github.com/acme/new', '2026-12-20'), ('github.com/acme/after', '2026-12-20'),
                    ('GitHub.com/Acme/Before', '2026-12-20')";
    execute(&pool, &POLICIES.replace("{received}", received)).await;
    execute(
        &pool,
        &KEPT.replace("case when p.source like '%after' then p.id end", "p.id"),
    )
    .await;
    // The merge of the previous release leads the name to the registered repository first.
    execute(
        &pool,
        "update repository_names
         set repository_id = (select id from repositories where platform_id = 7)
         where name = 'github.com/acme/new';
         delete from repositories where name = 'github.com/acme/new'",
    )
    .await;

    for table in ["policy_states", "policy_binding_events"] {
        let numbers: Vec<Option<i64>> = sqlx::query_scalar(AssertSqlSafe(format!(
            "select r.platform_id from {table} as p join repositories as r on r.id = p.repository_id"
        )))
        .fetch_all(&pool)
        .await
        .expect("read the repositories");
        assert_eq!(numbers, [Some(7); 3], "{table}");
    }
}

// @verifies REQ-0191, REQ-0094: a policy that was bound under the new name of its repository and unbound under the former one stays bound when both become one binding, and one unbound under both names does not.
#[tokio::test]
async fn a_policy_bound_under_another_name_stays_bound() {
    let (_database, pool) = previous_release().await;
    MIGRATIONS.run_to(EXPANDED, &pool).await.expect("expand");
    execute(
        &pool,
        "delete from policy_binding_events;
         insert into policy_binding_events
             (platform, host, owner, source, path, ref, event, actor_id, actor_name, occurred_at)
         select 'github', 'github.com', 'acme', 'github.com/acme/' || source, path,
                'refs/heads/main', event, actor, 'Ada', at::timestamptz
         from (values ('before', 'moved', 'bound', 1, '2026-12-01'),
                      ('after', 'moved', 'bound', 2, '2026-12-11'),
                      ('before', 'moved', 'unbound', 3, '2026-12-12'),
                      ('before', 'ended', 'bound', 1, '2026-12-01'),
                      ('after', 'ended', 'bound', 2, '2026-12-11'),
                      ('after', 'ended', 'unbound', 2, '2026-12-12'),
                      ('before', 'ended', 'unbound', 3, '2026-12-13'),
                      ('before', 'both', 'bound', 1, '2026-12-01'),
                      ('after', 'both', 'bound', 2, '2026-12-11'))
             as events (source, path, event, actor, at)",
    )
    .await;

    MIGRATIONS.run_to(COMBINED, &pool).await.expect("combine");

    let latest: Vec<(String, String, i64, String)> = sqlx::query_as(
        "select distinct on (repository_id, path, ref)
                path, event, actor_id, to_char(occurred_at, 'DD')
         from policy_binding_events
         order by repository_id, path, ref, id desc",
    )
    .fetch_all(&pool)
    .await
    .expect("read the latest events");
    let row = |path: &str, event: &str, actor, day: &str| {
        (path.to_owned(), event.to_owned(), actor, day.to_owned())
    };
    assert_eq!(
        latest,
        [
            row("both", "bound", 2, "11"),
            row("ended", "unbound", 3, "13"),
            row("moved", "bound", 2, "12"),
        ]
    );
    let events: i64 = sqlx::query_scalar("select count(*) from policy_binding_events")
        .fetch_one(&pool)
        .await
        .expect("count the events");
    assert_eq!(events, 10);
}
