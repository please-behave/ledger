mod support {
    pub mod postgres;
}

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use support::postgres::postgres;

const MIGRATIONS: Migrator = sqlx::migrate!();
const PREVIOUS_RELEASE: i64 = 20_261_215_000_001;
const LOWERCASED: i64 = 20_261_216_000_000;
const POLICY: &str = "
    insert into policy_registrations (source, path, ref, version, commit_sha, document, digest, sender)
    values ('github.com/policies', '.', 'refs/heads/main', '1.0', repeat('a', 40), '{}', 'digest',
            'github.com/policies');
    insert into policy_classes (source, path, ref, version_key, class_id, type, attribute_name)
    values ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'listed', 'repositories', null),
           ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'tier', 'attribute', 'tier');
    insert into policy_class_values (source, path, ref, version_key, class_id, value)
    values ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'listed', 'github.com/Acme/Tool'),
           ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'listed', 'github.com/acme/TOOL'),
           ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'listed', 'GitHub.com/Acme/Site'),
           ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'tier', 'Critical');
    insert into policy_waivers
        (source, path, ref, version_key, repository, rule_set_source, rule_set_path, rule_set_id,
         reason, expires)
    values ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'github.com/Acme/Tool',
            'github.com/sets', 'sets', 'base', 'Earlier.', '2027-01-01'),
           ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'github.com/acme/tool',
            'github.com/sets', 'sets', 'base', 'Later.', '2027-02-01'),
           ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'github.com/Acme/Tool',
            'github.com/sets', 'sets', 'extra', 'Only one.', '2027-01-01');
    insert into policy_binding_events
        (platform, host, owner, source, path, ref, event, actor_id, actor_name)
    values ('github', 'GitHub.com', 'Acme', 'github.com/policies', '.', 'refs/heads/main', 'bound',
            5, 'Ada');
    insert into repository_monitoring (repository, mode, note, set_by, set_by_name, set_at)
    values ('github.com/Acme/Tool', 'ignored', 'Older.', '5', 'Ada', '2026-12-01T00:00:00Z'),
           ('github.com/acme/tool', 'lenient', 'Newer.', '5', 'Ada', '2026-12-02T00:00:00Z'),
           ('github.com/Acme/Site', 'ignored', 'Only one.', '5', 'Ada', '2026-12-01T00:00:00Z');";
const NORMALIZED_WAIVER: &str = "
    insert into policy_waivers
        (source, path, ref, version_key, repository, rule_set_source, rule_set_path, rule_set_id,
         reason, expires)
    values ('github.com/policies', '.', 'refs/heads/main', array[1, 0, 0], 'github.com/acme/site',
            'github.com/sets', 'sets', 'base', 'New.', '2027-01-01')";

async fn rows(pool: &PgPool, query: &'static str) -> Vec<String> {
    sqlx::query_scalar(query)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|error| panic!("{query}: {error}"))
}

// @verifies REQ-0002, REQ-0117: migrate lowercases the repository identities of policy classes, waivers, bindings and monitoring written on the schema of the previous release, keeping the waiver that expires last and the newest monitoring setting of several spellings, and the schema still accepts plain SQL.
#[tokio::test]
async fn the_migration_lowercases_the_identities_people_wrote() {
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PREVIOUS_RELEASE, &pool)
        .await
        .expect("apply the previous release");
    sqlx::raw_sql(POLICY)
        .execute(&pool)
        .await
        .expect("identities of the previous release");

    MIGRATIONS.run_to(LOWERCASED, &pool).await.expect("migrate");

    assert_eq!(
        rows(
            &pool,
            "select class_id || ' ' || value from policy_class_values order by 1"
        )
        .await,
        [
            "listed github.com/acme/site",
            "listed github.com/acme/tool",
            "tier Critical"
        ]
    );
    assert_eq!(
        rows(
            &pool,
            "select rule_set_id || ' ' || repository || ' ' || reason from policy_waivers order by 1"
        )
        .await,
        [
            "base github.com/acme/tool Later.",
            "extra github.com/acme/tool Only one."
        ]
    );
    assert_eq!(
        rows(
            &pool,
            "select host || ' ' || owner from policy_binding_events"
        )
        .await,
        ["github.com acme"]
    );
    assert_eq!(
        rows(
            &pool,
            "select repository || ' ' || note from repository_monitoring order by 1"
        )
        .await,
        [
            "github.com/acme/site Only one.",
            "github.com/acme/tool Newer."
        ]
    );
    sqlx::raw_sql(NORMALIZED_WAIVER)
        .execute(&pool)
        .await
        .expect("a waiver written after the migration");
}
