mod support {
    pub mod migrated;
    pub mod postgres;
}

use ledger::viewer_access::Visibility;
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use support::migrated::{migrated_pool, migrated_postgres};
use support::postgres::postgres;

const ATTESTATION_ID: &str = "'0192f0a0-0000-7000-8000-000000000001'::uuid";
const OTHER_ID: &str = "'0192f0a0-0000-7000-8000-000000000002'::uuid";
const SHA1: &str = "'0123456789abcdef0123456789abcdef01234567'";

const ATTESTATION: [(&str, &str); 8] = [
    ("id", ATTESTATION_ID),
    ("sender", "'ci'"),
    ("repository", "'github.com/owner/name'"),
    ("commit_sha", SHA1),
    ("execution_points", "array['pre-push']"),
    ("overall", "'PASS'"),
    ("schema_version", "1"),
    ("document", "'{}'::jsonb"),
];

const RESULT: [(&str, &str); 5] = [
    ("attestation_id", ATTESTATION_ID),
    ("position", "0"),
    ("rule_id", "'format'"),
    ("kind", "'check'"),
    ("status", "'PASS'"),
];

async fn insert(
    pool: &PgPool,
    table: &str,
    row: &[(&str, &str)],
    overrides: &[(&str, &str)],
) -> Result<(), sqlx::Error> {
    let value = |column: &str, default: &str| {
        overrides
            .iter()
            .find(|(name, _)| *name == column)
            .map_or(default.to_string(), |(_, value)| (*value).to_string())
    };
    let columns: Vec<&str> = row.iter().map(|(column, _)| *column).collect();
    let values: Vec<String> = row
        .iter()
        .map(|(column, default)| value(column, default))
        .collect();
    let sql = format!(
        "insert into {table} ({}) values ({})",
        columns.join(", "),
        values.join(", ")
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .map(|_| ())
}

async fn insert_attestation(pool: &PgPool, overrides: &[(&str, &str)]) -> Result<(), sqlx::Error> {
    insert(pool, "attestations", &ATTESTATION, overrides).await
}

async fn insert_result(pool: &PgPool, overrides: &[(&str, &str)]) -> Result<(), sqlx::Error> {
    insert(pool, "attestation_results", &RESULT, overrides).await
}

async fn exists(pool: &PgPool, relation: &str) -> bool {
    sqlx::query_scalar("select to_regclass($1) is not null")
        .bind(relation)
        .fetch_one(pool)
        .await
        .expect("query the catalog")
}

async fn migrations_applied(pool: &PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from _sqlx_migrations where success")
        .fetch_one(pool)
        .await
        .expect("count the migrations")
}

// @verifies REQ-0002: migrate creates the complete schema and succeeds again without change.
#[tokio::test]
async fn migrate_creates_the_schema_and_is_idempotent() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let applied = migrations_applied(&pool).await;

    ledger::database::migrate(&pool)
        .await
        .expect("a second migrate");

    assert!(exists(&pool, "attestations").await);
    assert!(exists(&pool, "attestation_results").await);
    assert!(exists(&pool, "rule_registrations").await);
    assert!(exists(&pool, "rule_set_registrations").await);
    assert!(exists(&pool, "release_facts").await);
    assert!(exists(&pool, "deployment_targets").await);
    assert!(exists(&pool, "deployment_events").await);
    assert!(exists(&pool, "repository_inventory").await);
    assert!(exists(&pool, "repository_head_observations").await);
    assert!(exists(&pool, "collector_heartbeats").await);
    assert!(exists(&pool, "commit_links").await);
    for table in ["pushes", "push_ref_updates", "push_commits"] {
        assert!(exists(&pool, table).await, "{table} exists");
    }
    assert!(exists(&pool, "repository_monitoring").await);
    for index in [
        "attestations_latest_idx",
        "attestations_repository_commit_idx",
        "attestation_results_rule_id_idx",
        "attestation_results_rule_identity_version_idx",
        "deployment_events_current_idx",
        "commit_links_run_idx",
        "commit_links_commit_idx",
        "attestations_run_idx",
        "push_commits_commit_idx",
        "push_ref_updates_push_idx",
        "push_commits_push_idx",
        "attestations_latest_context_idx",
        "attestations_repository_context_recent_idx",
    ] {
        assert!(exists(&pool, index).await, "{index} exists");
    }
    assert_eq!(migrations_applied(&pool).await, applied);
}

// @verifies REQ-0028: legacy results read as unregistered after the schema is expanded.
#[tokio::test]
async fn rule_identity_migrations_preserve_existing_rows_and_legacy_inserts() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const ORIGINAL_SCHEMA: i64 = 20_261_121_000_000;
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(ORIGINAL_SCHEMA, &pool)
        .await
        .expect("apply the original schema");
    insert_attestation(&pool, &[])
        .await
        .expect("an attestation");
    insert_result(&pool, &[]).await.expect("an existing result");

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");
    insert_result(&pool, &[("position", "1")])
        .await
        .expect("a result inserted by an older build");

    let results: Vec<(String, bool)> = sqlx::query_as(
        "select rule_id, rule_source is null and rule_path is null and rule_local_id is null \
         and rule_version is null and rule_digest is null \
         from attestation_results order by position",
    )
    .fetch_all(&pool)
    .await
    .expect("read both legacy results");
    assert_eq!(
        results,
        [("format".to_owned(), true), ("format".to_owned(), true)]
    );

    let id = sqlx::query_scalar("select id from attestations")
        .fetch_one(&pool)
        .await
        .expect("the legacy attestation ID");
    sqlx::raw_sql(
        "insert into repository_inventory
             (platform, host, owner, name, sender, default_branch, archived, fork,
              first_seen_at, last_seen_at)
         values ('github', 'github.com', 'owner', 'name', 'test', 'main', false, false, now(), now());
         insert into repository_access (platform, host, owner, name, coverage, read_at)
         values ('github', 'github.com', 'owner', 'name', 'all', now());
         insert into repository_access_users
             (platform, host, owner, name, user_id, permission, administrator)
         values ('github', 'github.com', 'owner', 'name', 1, 'pull', false)",
    )
    .execute(&pool)
    .await
    .expect("list the viewer on the repository");
    let attestation =
        ledger::database::attestation(&pool, id, Visibility::new(1, chrono::TimeDelta::hours(1)))
            .await
            .expect("read the legacy attestation")
            .expect("the legacy attestation exists");
    let response = serde_json::to_value(attestation).expect("serialize the response");
    let unregistered = serde_json::json!({"status": "unverified", "reason": "unregistered"});
    assert_eq!(response["results"][0]["verification"], unregistered);
    assert_eq!(response["results"][1]["verification"], unregistered);

    let (valid, definition): (bool, String) = sqlx::query_as(
        "select indisvalid, pg_get_indexdef(indexrelid) from pg_index \
         where indexrelid = 'attestation_results_rule_identity_version_idx'::regclass",
    )
    .fetch_one(&pool)
    .await
    .expect("read the lookup index");
    assert!(valid, "the concurrent index build completed");
    assert!(definition.contains("(rule_source, rule_path, rule_local_id, rule_version)"));
}

#[tokio::test]
async fn rule_registry_migration_preserves_attestations_and_keys_versions() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_REGISTRY_SCHEMA: i64 = 20_261_122_000_001;
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_REGISTRY_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("an existing attestation");
    insert_result(&pool, &[]).await.expect("an existing result");
    assert!(!exists(&pool, "rule_registrations").await);

    ledger::database::migrate(&pool)
        .await
        .expect("add the rule registry");
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("an attestation inserted by an older build");
    insert_result(&pool, &[("attestation_id", OTHER_ID)])
        .await
        .expect("a result inserted by an older build");
    let positions: Vec<i32> = sqlx::query_scalar("select position from attestation_results")
        .fetch_all(&pool)
        .await
        .expect("both attestations retain their results");
    assert_eq!(positions, [0, 0]);

    let insert_version = |version: &'static str| {
        sqlx::query_scalar::<_, bool>(
            "insert into rule_registrations \
             (source, path, id, version, kind, digest, sender, commit_sha) \
             values ($1, $2, $3, $4, 'check', $5, $6, $7) \
             returning registered_at is not null",
        )
        .bind("github.com/owner/name")
        .bind("rules/format")
        .bind("format")
        .bind(version)
        .bind("v1:sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        .bind("ci")
        .bind("0123456789abcdef0123456789abcdef01234567")
        .fetch_one(&pool)
    };
    assert!(insert_version("1.0").await.expect("the first version"));
    assert!(insert_version("1.1").await.expect("a second version"));
    let duplicate = insert_version("1.0").await.expect_err("the key is unique");
    assert!(matches!(duplicate, sqlx::Error::Database(error) if error.is_unique_violation()));
}

#[tokio::test]
async fn rule_set_registry_migration_preserves_rules_and_stores_set_versions() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_SET_REGISTRY_SCHEMA: i64 = 20_261_122_000_002;
    const SOURCE: &str = "github.com/owner/name";
    const DIGEST: &str =
        "v1:sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const DESCRIPTION: &str = "First line\r\nSecond line";
    const KNOWLEDGE: &str = r#"{ "purpose": "First line\r\nSecond line" }"#;

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_SET_REGISTRY_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let insert_rule = |version: &'static str| {
        sqlx::query(
            "insert into rule_registrations \
             (source, path, id, version, kind, digest, sender, commit_sha) \
             values ($1, '.', 'format', $2, 'check', $3, 'ci', $4)",
        )
        .bind(SOURCE)
        .bind(version)
        .bind(DIGEST)
        .bind(COMMIT)
        .execute(&pool)
    };
    insert_rule("1.0").await.expect("an existing rule");
    assert!(!exists(&pool, "rule_set_registrations").await);

    ledger::database::migrate(&pool)
        .await
        .expect("add the Rule Set registry");
    insert_rule("1.1").await.expect("a legacy rule insert");
    let rule_versions: Vec<String> =
        sqlx::query_scalar("select version from rule_registrations order by version")
            .fetch_all(&pool)
            .await
            .expect("read both rule versions");
    assert_eq!(rule_versions, ["1.0", "1.1"]);

    let members = serde_json::json!([{
        "source": SOURCE,
        "path": ".",
        "id": "format",
        "version": "1.0",
        "digest": DIGEST,
        "enabled": false
    }]);
    let insert_set = |version: &'static str| {
        sqlx::query(
            "insert into rule_set_registrations \
             (source, path, id, version, name, description, knowledge, members, digest, sender, commit_sha) \
             values ($1, '.', 'conventions', $2, 'Conventions', $3, $4::text::json, $5::text::json, $6, 'ci', $7)",
        )
        .bind(SOURCE)
        .bind(version)
        .bind(DESCRIPTION)
        .bind(KNOWLEDGE)
        .bind(members.to_string())
        .bind(DIGEST)
        .bind(COMMIT)
        .execute(&pool)
    };
    insert_set("1.0").await.expect("the first set version");
    insert_set("1.1").await.expect("a second set version");
    let duplicate = insert_set("1.0").await.expect_err("the set key is unique");
    assert!(matches!(duplicate, sqlx::Error::Database(error) if error.is_unique_violation()));

    let stored: serde_json::Value = sqlx::query_scalar(
        "select json_build_object( \
             'name', name, 'description', description, 'knowledge', knowledge::text, \
             'members', members, 'digest', digest, 'sender', sender, 'commit', commit_sha, \
             'timestamp_set', registered_at is not null) \
         from rule_set_registrations where source = $1 and path = '.' \
           and id = 'conventions' and version = '1.0'",
    )
    .bind(SOURCE)
    .fetch_one(&pool)
    .await
    .expect("read the first set version");
    assert_eq!(
        stored,
        serde_json::json!({
            "name": "Conventions",
            "description": DESCRIPTION,
            "knowledge": KNOWLEDGE,
            "members": members,
            "digest": DIGEST,
            "sender": "ci",
            "commit": COMMIT,
            "timestamp_set": true
        })
    );
}

#[tokio::test]
async fn registration_version_migrations_preserve_legacy_reads_and_writes() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_EXPANSION_SCHEMA: i64 = 20_261_209_000_000;
    const VALIDATED_SCHEMA: i64 = 20_261_212_000_001;
    const DIGEST: &str =
        "v1:sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    let database = postgres().await;
    let pool = PgPool::connect(&database.url).await.expect("connect");
    let insert_versions = |version: &str| {
        [
            sqlx::query(
                "insert into rule_registrations
                    (source, path, id, version, kind, digest, sender, commit_sha)
                 values ('github.com/owner/name', '.', 'format', $1, 'check', $2, 'ci', $3)",
            ),
            sqlx::query(
                "insert into rule_set_registrations
                    (source, path, id, version, members, digest, sender, commit_sha)
                 values ('github.com/owner/name', '.', 'conventions', $1, '[]', $2, 'ci', $3)",
            ),
        ]
        .map(|query| query.bind(version.to_owned()).bind(DIGEST).bind(COMMIT))
    };

    MIGRATIONS
        .run_to(PRE_EXPANSION_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    for insert in insert_versions("1.0") {
        insert.execute(&pool).await.expect("store a legacy version");
    }

    MIGRATIONS
        .run_to(VALIDATED_SCHEMA, &pool)
        .await
        .expect("expand and validate the version constraints");
    let max_version = format!("1.2.{}", "9".repeat(60));
    for version in ["1.1", "1.1.1", max_version.as_str()] {
        for insert in insert_versions(version) {
            insert
                .execute(&pool)
                .await
                .expect("store an allowed version");
        }
    }
    let (rules, sets): (Vec<String>, Vec<String>) = sqlx::query_as(
        "select array(select version from rule_registrations order by version),
                array(select version from rule_set_registrations order by version)",
    )
    .fetch_one(&pool)
    .await
    .expect("read the original and new versions");
    assert_eq!(rules, ["1.0", "1.1", "1.1.1", max_version.as_str()]);
    assert_eq!(sets, rules);

    let too_long = format!("{max_version}9");
    for version in ["1", "1.2.3.4", "01.2", "1.2.", "1.2.03", &too_long] {
        for insert in insert_versions(version) {
            let invalid = insert
                .execute(&pool)
                .await
                .expect_err("reject invalid version");
            assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));
        }
    }
}

#[tokio::test]
async fn rule_manifest_migration_preserves_legacy_reads_and_writes() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_MANIFEST_SCHEMA: i64 = 20_261_212_000_001;
    const MANIFEST_SCHEMA: i64 = 20_261_212_000_002;
    const V1_DIGEST: &str =
        "v1:sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const V2_DIGEST: &str =
        "v2:sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    let database = postgres().await;
    let pool = PgPool::connect(&database.url).await.expect("connect");
    let insert_legacy = async |version: &str| {
        sqlx::query(
            "insert into rule_registrations
                 (source, path, id, version, kind, name, digest, sender, commit_sha)
             values ('github.com/owner/name', '.', 'format', $1, 'check', 'Format', $2, 'ci', $3)",
        )
        .bind(version)
        .bind(V1_DIGEST)
        .bind(COMMIT)
        .execute(&pool)
        .await
        .expect("write a registration through the legacy columns");
    };

    MIGRATIONS
        .run_to(PRE_MANIFEST_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_legacy("1.0").await;

    MIGRATIONS
        .run_to(MANIFEST_SCHEMA, &pool)
        .await
        .expect("add the definition and file manifest columns");
    insert_legacy("1.1").await;

    let legacy: Vec<(String, String, String)> =
        sqlx::query_as("select version, name, digest from rule_registrations order by version")
            .fetch_all(&pool)
            .await
            .expect("read both registrations through the legacy columns");
    assert_eq!(
        legacy,
        [
            ("1.0".into(), "Format".into(), V1_DIGEST.into()),
            ("1.1".into(), "Format".into(), V1_DIGEST.into()),
        ]
    );
    let missing: i64 = sqlx::query_scalar(
        "select count(*) from rule_registrations where definition is null and file_manifest is null",
    )
    .fetch_one(&pool)
    .await
    .expect("read the new columns of legacy registrations");
    assert_eq!(missing, 2);

    let definition = serde_json::json!({"timeout_seconds": 30, "check": {"command": "./check.sh"}});
    let hash = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let manifest = serde_json::json!({
        "files": {"check.sh": hash},
        "shared_files": {"shared/helpers.sh": hash}
    });
    let stored: (serde_json::Value, serde_json::Value) = sqlx::query_as(
        "insert into rule_registrations
             (source, path, id, version, kind, digest, sender, commit_sha, definition, file_manifest)
         values ('github.com/owner/name', '.', 'format', '2.0', 'check', $1, 'ci', $2, $3, $4)
         returning definition, file_manifest",
    )
    .bind(V2_DIGEST)
    .bind(COMMIT)
    .bind(&definition)
    .bind(&manifest)
    .fetch_one(&pool)
    .await
    .expect("store a definition and a file manifest");
    assert_eq!(stored, (definition, manifest));
}

#[tokio::test]
async fn rule_set_definition_migration_preserves_legacy_reads_and_writes() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_DEFINITION_SCHEMA: i64 = 20_261_212_000_002;
    const DEFINITION_SCHEMA: i64 = 20_261_212_000_003;
    const V1_DIGEST: &str =
        "v1:sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const V2_DIGEST: &str =
        "v2:sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    let database = postgres().await;
    let pool = PgPool::connect(&database.url).await.expect("connect");
    let insert_legacy = async |version: &str| {
        sqlx::query(
            "insert into rule_set_registrations
                 (source, path, id, version, name, members, digest, sender, commit_sha)
             values ('github.com/owner/name', '.', 'conventions', $1, 'Conventions', '[]', $2, 'ci', $3)",
        )
        .bind(version)
        .bind(V1_DIGEST)
        .bind(COMMIT)
        .execute(&pool)
        .await
        .expect("write a set registration through the legacy columns");
    };

    MIGRATIONS
        .run_to(PRE_DEFINITION_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_legacy("1.0").await;

    MIGRATIONS
        .run_to(DEFINITION_SCHEMA, &pool)
        .await
        .expect("add the set definition and allow v2 digests");
    insert_legacy("1.1").await;

    let legacy: Vec<(String, String, String)> =
        sqlx::query_as("select version, name, digest from rule_set_registrations order by version")
            .fetch_all(&pool)
            .await
            .expect("read both set registrations through the legacy columns");
    assert_eq!(
        legacy,
        [
            ("1.0".into(), "Conventions".into(), V1_DIGEST.into()),
            ("1.1".into(), "Conventions".into(), V1_DIGEST.into()),
        ]
    );
    let missing: i64 =
        sqlx::query_scalar("select count(*) from rule_set_registrations where definition is null")
            .fetch_one(&pool)
            .await
            .expect("read the new column of legacy set registrations");
    assert_eq!(missing, 2);

    let definition =
        serde_json::json!({"version": "2.0", "name": "Conventions", "run_at": ["pre-push"]});
    let insert_v2 = async |version: &str, digest: &str| {
        sqlx::query_as::<_, (serde_json::Value, String)>(
            "insert into rule_set_registrations
                 (source, path, id, version, members, digest, sender, commit_sha, definition)
             values ('github.com/owner/name', '.', 'conventions', $1, '[]', $2, 'ci', $3, $4)
             returning definition, digest",
        )
        .bind(version)
        .bind(digest)
        .bind(COMMIT)
        .bind(&definition)
        .fetch_one(&pool)
        .await
    };
    let stored = insert_v2("2.0", V2_DIGEST)
        .await
        .expect("store a set definition and its v2 digest");
    assert_eq!(stored, (definition.clone(), V2_DIGEST.into()));

    let invalid = insert_v2("2.1", &V2_DIGEST.replacen("v2:", "v3:", 1))
        .await
        .expect_err("reject an unknown set digest scheme");
    assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));
}

#[tokio::test]
async fn rule_set_binding_migration_preserves_attestations_and_legacy_inserts() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_BINDING_SCHEMA: i64 = 20_261_125_000_000;

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_BINDING_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("an existing attestation");
    insert_result(&pool, &[]).await.expect("an existing result");

    ledger::database::migrate(&pool)
        .await
        .expect("add Rule Set bindings");
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("an attestation inserted by an older build");

    let records: Vec<(String, serde_json::Value, serde_json::Value)> =
        sqlx::query_as("select overall, document, rule_sets from attestations order by id")
            .fetch_all(&pool)
            .await
            .expect("read the original and legacy rows");
    assert_eq!(
        records,
        vec![
            (
                "PASS".to_owned(),
                serde_json::json!({}),
                serde_json::json!([])
            );
            2
        ]
    );
    let rule_id: String = sqlx::query_scalar("select rule_id from attestation_results")
        .fetch_one(&pool)
        .await
        .expect("read the original result");
    assert_eq!(rule_id, "format");

    let bindings = serde_json::json!([{
        "source": "github.com/owner/unregistered",
        "path": ".",
        "id": "conventions",
        "version": "1.0",
        "execution_points": ["pre-push", "release"]
    }]);
    let stored: serde_json::Value = sqlx::query_scalar(
        "insert into attestations (
             id, sender, repository, commit_sha, execution_points, overall, schema_version,
             document, rule_sets
         )
         values ($1, 'ci', 'github.com/owner/name', $2, array['pre-push', 'release'],
                 'PASS', 1, '{}', $3)
         returning rule_sets",
    )
    .bind(uuid::Uuid::now_v7())
    .bind("0123456789abcdef0123456789abcdef01234567")
    .bind(&bindings)
    .fetch_one(&pool)
    .await
    .expect("store a binding for an unregistered set");
    assert_eq!(stored, bindings);
}

#[tokio::test]
async fn release_fact_migration_preserves_attestations_and_keys_releases_by_repository() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_RELEASE_FACT_SCHEMA: i64 = 20_261_125_000_001;
    const REPOSITORY: &str = "example.com/owner/project";
    const VERSION: &str = "November release";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER_COMMIT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_RELEASE_FACT_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("insert an existing attestation");
    assert!(!exists(&pool, "release_facts").await);

    ledger::database::migrate(&pool)
        .await
        .expect("add release fact storage");
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("insert an attestation through the old columns");

    let insert_release = |repository: &str, version: &str, commit: &str, sender, method| {
        sqlx::query(
            "insert into release_facts (repository, version, commit_sha, sender, auth_method) \
             values ($1, $2, $3, $4, $5)",
        )
        .bind(repository.to_owned())
        .bind(version.to_owned())
        .bind(commit.to_owned())
        .bind(sender)
        .bind(method)
        .execute(&pool)
    };
    insert_release(REPOSITORY, VERSION, COMMIT, "ci", "api_key")
        .await
        .expect("store a release without an attestation");
    insert_release(
        "github.com/owner/project",
        VERSION,
        OTHER_COMMIT,
        "github.com/owner/project",
        "github_oidc",
    )
    .await
    .expect("store the same version for another repository with a SHA-256 commit");
    let duplicate = insert_release(REPOSITORY, VERSION, OTHER_COMMIT, "other", "api_key")
        .await
        .expect_err("the repository and version identify one record");
    assert!(matches!(duplicate, sqlx::Error::Database(error) if error.is_unique_violation()));

    let long_version = "x".repeat(257);
    for (version, commit, method) in [
        ("", COMMIT, "api_key"),
        (&long_version, COMMIT, "api_key"),
        ("short commit", "0123456", "api_key"),
        ("unknown method", COMMIT, "unknown"),
    ] {
        let invalid = insert_release(REPOSITORY, version, commit, "ci", method)
            .await
            .expect_err("invalid release facts violate a constraint");
        assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));
    }

    let stored: (String, String, String, bool) = sqlx::query_as(
        "select commit_sha, sender, auth_method, received_at is not null \
         from release_facts where repository = $1 and version = $2",
    )
    .bind(REPOSITORY)
    .bind(VERSION)
    .fetch_one(&pool)
    .await
    .expect("read the first release");
    assert_eq!(stored, (COMMIT.into(), "ci".into(), "api_key".into(), true));
    let attestation_count: i64 = sqlx::query_scalar("select count(*) from attestations")
        .fetch_one(&pool)
        .await
        .expect("count attestations after storing the release facts");
    assert_eq!(attestation_count, 2);
}

#[tokio::test]
async fn deployment_target_migration_preserves_attestations_and_keys_targets_by_owner() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_TARGET_SCHEMA: i64 = 20_261_125_000_002;
    const OWNER: &str = "github.com/owner/project";
    const NAME: &str = "production.eu-west_1";
    const DESCRIPTION: &str = "Production in Europe";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_TARGET_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("insert an existing attestation");
    assert!(!exists(&pool, "deployment_targets").await);

    ledger::database::migrate(&pool)
        .await
        .expect("add deployment target storage");
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("insert an attestation through the old columns");

    let insert_target = |owner: &str, name: &str, description: Option<&str>| {
        sqlx::query("insert into deployment_targets (owner, name, description) values ($1, $2, $3)")
            .bind(owner.to_owned())
            .bind(name.to_owned())
            .bind(description.map(str::to_owned))
            .execute(&pool)
    };
    insert_target(OWNER, NAME, Some(DESCRIPTION))
        .await
        .expect("store a target with a description");
    insert_target("deployment-ci", NAME, None)
        .await
        .expect("store the same name for another owner without a description");
    let duplicate = insert_target(OWNER, NAME, Some("Different description"))
        .await
        .expect_err("the owner and name identify one target");
    assert!(matches!(duplicate, sqlx::Error::Database(error) if error.is_unique_violation()));

    let long_name = "x".repeat(65);
    let long_description = "é".repeat(513);
    for (owner, name, description) in [
        ("", "valid", None),
        (OWNER, "", None),
        (OWNER, "-production", None),
        (OWNER, "production west", None),
        (OWNER, &long_name, None),
        (OWNER, "valid", Some("")),
        (OWNER, "valid", Some(long_description.as_str())),
    ] {
        let invalid = insert_target(owner, name, description)
            .await
            .expect_err("invalid targets violate a constraint");
        assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));
    }

    let description: String = sqlx::query_scalar(
        "select description from deployment_targets where owner = $1 and name = $2",
    )
    .bind(OWNER)
    .bind(NAME)
    .fetch_one(&pool)
    .await
    .expect("read the first target description");
    assert_eq!(description, DESCRIPTION);
    let attestation_count: i64 = sqlx::query_scalar("select count(*) from attestations")
        .fetch_one(&pool)
        .await
        .expect("count attestations after storing deployment targets");
    assert_eq!(attestation_count, 2);
}

#[tokio::test]
async fn deployment_event_migration_preserves_targets_and_accepts_rollback_history() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_DEPLOYMENT_SCHEMA: i64 = 20_261_126_000_000;
    const OWNER: &str = "github.com/owner/infra";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_DEPLOYMENT_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    sqlx::query("insert into deployment_targets (owner, name) values ($1, 'production')")
        .bind(OWNER)
        .execute(&pool)
        .await
        .expect("register a target before migration");
    assert!(!exists(&pool, "deployment_events").await);

    ledger::database::migrate(&pool)
        .await
        .expect("add deployment event storage");
    sqlx::query("insert into deployment_targets (owner, name) values ($1, 'staging')")
        .bind(OWNER)
        .execute(&pool)
        .await
        .expect("register another target through the existing schema");

    let insert_event = |sender: &str, version: Option<&str>, commit: Option<&str>| {
        sqlx::query_scalar::<_, bool>(
            "insert into deployment_events
                 (sender, target_name, repository, version, commit_sha, auth_method)
             values ($1, 'production', 'github.com/owner/software', $2, $3, 'github_oidc')
             returning received_at = statement_timestamp()",
        )
        .bind(sender.to_owned())
        .bind(version.map(str::to_owned))
        .bind(commit.map(str::to_owned))
        .fetch_one(&pool)
    };
    for (version, commit) in [(Some("v1"), None), (None, Some(COMMIT)), (Some("v1"), None)] {
        assert!(
            insert_event(OWNER, version, commit)
                .await
                .expect("store the deployment with a database receipt time")
        );
    }
    let history: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "select version, commit_sha from deployment_events order by received_at, id",
    )
    .fetch_all(&pool)
    .await
    .expect("read deployment history");
    assert_eq!(
        history,
        [
            (Some("v1".into()), None),
            (None, Some(COMMIT.into())),
            (Some("v1".into()), None),
        ]
    );

    let unregistered = insert_event("github.com/another/infra", Some("v1"), None)
        .await
        .expect_err("the sender must own the target");
    assert!(
        matches!(unregistered, sqlx::Error::Database(error) if error.is_foreign_key_violation())
    );
    for (version, commit) in [
        (None, None),
        (Some("v1"), Some(COMMIT)),
        (None, Some("abc123")),
    ] {
        let invalid = insert_event(OWNER, version, commit)
            .await
            .expect_err("the event needs exactly one valid version or commit");
        assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));
    }
}

#[tokio::test]
async fn platform_fact_migration_preserves_attestations_and_keys_facts() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_PLATFORM_FACTS_SCHEMA: i64 = 20_261_126_000_002;
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER_COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_PLATFORM_FACTS_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("insert an existing attestation");

    ledger::database::migrate(&pool)
        .await
        .expect("add platform fact storage");
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("insert an attestation through the old columns");

    let insert_inventory = |platform: &'static str, host: &'static str| {
        sqlx::query(
            "insert into repository_inventory
                 (platform, host, owner, name, sender, default_branch,
                  archived, fork, first_seen_at, last_seen_at)
             values ($1, $2, 'owner', 'name', 'collector', 'main',
                     false, false, now(), now())
             on conflict (platform, host, owner, name) do nothing",
        )
        .bind(platform)
        .bind(host)
        .execute(&pool)
    };
    for (platform, host, inserted) in [
        ("github", "github.com", 1),
        ("github", "github.com", 0),
        ("github", "git.example.com", 1),
        ("another-platform", "github.com", 1),
    ] {
        let result = insert_inventory(platform, host)
            .await
            .expect("store inventory by qualified identity");
        assert_eq!(result.rows_affected(), inserted);
    }

    let joined: i64 = sqlx::query_scalar(
        "select count(*) from repository_inventory
         join attestations using (repository)
         where platform = 'github'",
    )
    .fetch_one(&pool)
    .await
    .expect("join inventory to normalized attestation identities");
    assert_eq!(joined, 2);

    let insert_head = |commit: &'static str, observation: &'static str| {
        sqlx::query(
            "insert into repository_head_observations
                 (platform, host, owner, name, sender, branch, commit_sha, committed_at, observed_at)
             values ('github', 'github.com', 'owner', 'name', 'collector', 'main', $1,
                     '2026-11-25T00:00:00Z', $2::text::timestamptz)
             on conflict do nothing",
        )
        .bind(commit)
        .bind(observation)
        .execute(&pool)
    };
    for (commit, observation, inserted) in [
        (COMMIT, "2026-11-26T00:00:00Z", 1),
        (COMMIT, "2026-11-26T00:00:00Z", 0),
        (OTHER_COMMIT, "2026-11-26T00:05:00Z", 1),
        (COMMIT, "2026-11-26T00:10:00Z", 1),
    ] {
        let result = insert_head(commit, observation)
            .await
            .expect("store each distinct head observation");
        assert_eq!(result.rows_affected(), inserted);
    }
    let invalid = insert_head("0123456", "2026-11-26T00:15:00Z")
        .await
        .expect_err("a head requires a full commit ID");
    assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));

    for (sender, scope, inserted) in [
        ("collector", "owner/*", 1),
        ("collector", "owner/*", 0),
        ("collector", "owner/name", 1),
        ("other-collector", "owner/*", 1),
    ] {
        let result = sqlx::query(
            "insert into collector_heartbeats (sender, platform, host, scope, completed_at)
             values ($1, 'github', 'github.com', $2, now())
             on conflict do nothing",
        )
        .bind(sender)
        .bind(scope)
        .execute(&pool)
        .await
        .expect("store one heartbeat per sender and scope");
        assert_eq!(result.rows_affected(), inserted);
    }
}

// @verifies REQ-0001: migrate expands the previous release's schema without touching its data.
#[tokio::test]
async fn policy_normalization_migrations_preserve_registrations_and_store_properties() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_NORMALIZED_POLICIES_SCHEMA: i64 = 20_261_213_000_003;
    const NORMALIZED_POLICIES_SCHEMA: i64 = 20_261_213_000_008;

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_NORMALIZED_POLICIES_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    sqlx::query(
        "insert into policy_registrations
             (source, path, ref, version, commit_sha, document, digest, sender)
         values ('github.com/acme/policies', '.', 'refs/heads/main', '1.0', repeat('a', 40),
                 '{}', 'digest', 'github.com/acme/policies')",
    )
    .execute(&pool)
    .await
    .expect("register a policy before the expansion");

    MIGRATIONS
        .run_to(NORMALIZED_POLICIES_SCHEMA, &pool)
        .await
        .expect("add repository properties and normalized policies");

    let registrations: i64 = sqlx::query_scalar("select count(*) from policy_registrations")
        .fetch_one(&pool)
        .await
        .expect("read the registrations");
    assert_eq!(registrations, 1);

    sqlx::raw_sql(
        "insert into repository_properties
             (platform, host, owner, name, properties, since, coverage)
         values ('github', 'github.com', 'acme', 'app', '{\"team\":[\"core\"]}',
                 '2026-12-13T10:00:00Z', 'known');
         insert into repository_property_history
             (platform, host, owner, name, properties, coverage, observed_at)
         values ('github', 'github.com', 'acme', 'app', '{}', 'unknown', '2026-12-13T09:00:00Z'),
                ('github', 'github.com', 'acme', 'app', '{\"team\":[\"core\"]}', 'known',
                 '2026-12-13T10:00:00Z');
         insert into policy_classes (source, path, ref, version_key, class_id, type, attribute_name)
         select source, path, ref, version_key, class_id, type, attribute_name
         from policy_registrations,
              (values ('all', 'all', null), ('core', 'attribute', 'team'),
                      ('listed', 'repositories', null)) as c (class_id, type, attribute_name);
         insert into policy_class_values (source, path, ref, version_key, class_id, value)
         select source, path, ref, version_key, class_id, value
         from policy_registrations,
              (values ('core', 'core'), ('listed', 'acme/app')) as v (class_id, value);
         insert into policy_assignments
             (source, path, ref, version_key, position, rule_set_source, rule_set_path, rule_set_id)
         select source, path, ref, version_key, 0, 'github.com/acme/rules', 'sets', 'baseline'
         from policy_registrations;
         insert into policy_assignment_classes (source, path, ref, version_key, position, class_id)
         select source, path, ref, version_key, 0, class_id
         from policy_registrations, (values ('all'), ('core')) as c (class_id);
         insert into policy_assignment_stages
             (source, path, ref, version_key, position, stage_date, minimum_version)
         select source, path, ref, version_key, 0, stage_date::date, minimum_version
         from policy_registrations,
              (values ('2026-12-01', '1.2'), ('2027-01-01', '1.10.1')) as s (stage_date, minimum_version);",
    )
    .execute(&pool)
    .await
    .expect("write the new tables with plain SQL");

    let history: Vec<(String, String)> = sqlx::query_as(
        "select coverage, properties::text from repository_property_history
         where platform = 'github' and host = 'github.com' and owner = 'acme' and name = 'app'
         order by observed_at desc, id desc",
    )
    .fetch_all(&pool)
    .await
    .expect("read the history newest first");
    assert_eq!(
        history,
        [
            ("known".into(), "{\"team\": [\"core\"]}".into()),
            ("unknown".into(), "{}".into()),
        ]
    );

    let current: (String, String) = sqlx::query_as(
        "select coverage, properties->'team'->>0 from repository_properties
         where platform = 'github' and host = 'github.com' and owner = 'acme' and name = 'app'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the current properties");
    assert_eq!(current, ("known".into(), "core".into()));

    let stages: Vec<String> = sqlx::query_scalar(
        "select minimum_version from policy_assignment_stages order by minimum_version_key desc",
    )
    .fetch_all(&pool)
    .await
    .expect("read the stages by numeric version");
    assert_eq!(stages, ["1.10.1", "1.2"]);

    let classes: Vec<String> = sqlx::query_scalar(
        "select class_id from policy_assignment_classes where position = 0 order by class_id",
    )
    .fetch_all(&pool)
    .await
    .expect("read the assignment's classes");
    assert_eq!(classes, ["all", "core"]);

    let indexes: Vec<String> = sqlx::query_scalar(
        "select indexrelid::regclass::text from pg_index
         where indisvalid and indexrelid in (
             'repository_property_history_repository_time_idx'::regclass,
             'policy_class_values_value_idx'::regclass,
             'policy_assignment_classes_class_idx'::regclass)
         order by 1",
    )
    .fetch_all(&pool)
    .await
    .expect("read the evaluation indexes");
    assert_eq!(indexes.len(), 3);
}

#[tokio::test]
async fn valid_rows_are_accepted() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;

    insert_attestation(&pool, &[])
        .await
        .expect("a valid attestation");
    insert_attestation(
        &pool,
        &[
            ("id", OTHER_ID),
            ("commit_sha", &format!("'{}'", "a".repeat(64))),
        ],
    )
    .await
    .expect("a 64 character commit");
    insert_result(&pool, &[]).await.expect("a valid result");

    let received: bool =
        sqlx::query_scalar("select received_at is not null from attestations limit 1")
            .fetch_one(&pool)
            .await
            .expect("query");
    assert!(received, "the database sets the receipt time");
}

// @verifies REQ-0005: a non-check attestation can omit its commit and carry an agent.
#[tokio::test]
async fn optional_attestation_fields_migration_preserves_existing_and_legacy_rows() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_AGENT_SCHEMA: i64 = 20_261_126_000_003;
    const COMMIT: &str = "0123456789ABCDEF0123456789ABCDEF01234567";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_AGENT_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let quoted_commit = format!("'{COMMIT}'");
    insert_attestation(&pool, &[("commit_sha", &quoted_commit)])
        .await
        .expect("insert an existing attestation");

    ledger::database::migrate(&pool)
        .await
        .expect("expand attestation storage");
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("insert an attestation through the old columns");

    let stored: Vec<(String, Option<String>)> =
        sqlx::query_as("select commit_sha, agent from attestations order by id")
            .fetch_all(&pool)
            .await
            .expect("read both attestations");
    assert_eq!(
        stored,
        [
            (COMMIT.into(), None),
            (SHA1.trim_matches('\'').into(), None)
        ]
    );

    let insert = |points: &[&str], agent: Option<&str>| {
        sqlx::query_as::<_, (Option<String>, Option<String>)>(
            "insert into attestations
                 (id, sender, repository, execution_points, overall, schema_version, document, agent)
             values ($1, 'ci', 'github.com/owner/name', $2, 'PASS', 1, '{}', $3)
             returning commit_sha, agent",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(points.iter().map(|point| (*point).to_owned()).collect::<Vec<_>>())
        .bind(agent.map(str::to_owned))
        .fetch_one(&pool)
    };
    let agent = format!(" {} ", "é".repeat(254));
    for agent in [None, Some(agent.as_str())] {
        let row = insert(&["pre-commit"], agent)
            .await
            .expect("store an attestation without a commit");
        assert_eq!(row, (None, agent.map(str::to_owned)));
    }

    let long_agent = "é".repeat(257);
    for (points, agent) in [
        (&["pre-commit", "check"][..], None),
        (&["pre-commit"][..], Some("")),
        (&["pre-commit"][..], Some(long_agent.as_str())),
    ] {
        let invalid = insert(points, agent)
            .await
            .expect_err("the row violates a constraint");
        assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));
    }

    let nul_agent = insert(&["pre-commit"], Some("agent\0name"))
        .await
        .expect_err("PostgreSQL text rejects NUL");
    assert!(matches!(
        nul_agent,
        sqlx::Error::Database(error) if error.code().as_deref() == Some("22021")
    ));
}

// @verifies REQ-0065: the expansion preserves legacy rows and can store links before an attestation.
#[tokio::test]
async fn run_storage_migrations_preserve_legacy_rows_and_keep_links_in_receipt_order() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_RUN_SCHEMA: i64 = 20_261_203_000_000;
    const FIRST_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const SECOND_COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_RUN_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("insert an existing attestation");

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("insert an attestation through the old columns");

    let runs: Vec<Option<uuid::Uuid>> = sqlx::query_scalar("select run_id from attestations")
        .fetch_all(&pool)
        .await
        .expect("read both legacy rows");
    assert_eq!(runs, [None, None]);

    let run_id = uuid::Uuid::now_v7();
    for commit in [FIRST_COMMIT, SECOND_COMMIT, FIRST_COMMIT] {
        sqlx::query(
            "insert into commit_links (run_id, repository, sender, commit_sha)
             values ($1, 'github.com/owner/name', 'ci', $2)",
        )
        .bind(run_id)
        .bind(commit)
        .execute(&pool)
        .await
        .expect("append a link for a run that has not been stored");
    }

    let stored_run: uuid::Uuid = sqlx::query_scalar(
        "insert into attestations
             (id, sender, repository, execution_points, overall, schema_version, document, run_id)
         values ($1, 'ci', 'github.com/owner/name', array['pre-commit'], 'PASS', 1, '{}', $2)
         returning run_id",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(run_id)
    .fetch_one(&pool)
    .await
    .expect("store the run identifier");
    assert_eq!(stored_run, run_id);

    let commits: Vec<String> =
        sqlx::query_scalar("select commit_sha from commit_links where run_id = $1 order by id")
            .bind(run_id)
            .fetch_all(&pool)
            .await
            .expect("read the links in receipt order");
    assert_eq!(commits, [FIRST_COMMIT, SECOND_COMMIT, FIRST_COMMIT]);
}

// @verifies REQ-0065: the push expansion keeps the old shape of commit links and stores push records.
#[tokio::test]
async fn push_storage_migrations_keep_the_old_commit_link_shape() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_PUSH_SCHEMA: i64 = 20_261_216_000_000;
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_PUSH_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let run_id = uuid::Uuid::now_v7();
    sqlx::query(
        "insert into commit_links (run_id, repository, sender, commit_sha)
         values ($1, 'github.com/owner/name', 'ci', $2)",
    )
    .bind(run_id)
    .bind(COMMIT)
    .execute(&pool)
    .await
    .expect("store a link of the previous release");

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");
    assert!(ledger::database::schema_ready(&pool).await);
    sqlx::query(
        "insert into commit_links (run_id, repository, sender, commit_sha)
         values ($1, 'github.com/owner/name', 'ci', $2)",
    )
    .bind(run_id)
    .bind(COMMIT)
    .execute(&pool)
    .await
    .expect("insert a link through the old columns");

    let push_ids: Vec<Option<i64>> =
        sqlx::query_scalar("select push_id from commit_links where run_id = $1 order by id")
            .bind(run_id)
            .fetch_all(&pool)
            .await
            .expect("read the links through the old columns");
    assert_eq!(push_ids, [None, None]);

    let push_id: i64 = sqlx::query_scalar(
        "insert into pushes (repository, sender) values ('github.com/owner/name', 'ci')
         returning id",
    )
    .fetch_one(&pool)
    .await
    .expect("store a push without a pre-push run");
    sqlx::query(
        "insert into push_ref_updates (push_id, position, ref_name, old_sha, new_sha)
         values ($1, 0, 'refs/heads/main', null, $2)",
    )
    .bind(push_id)
    .bind(COMMIT)
    .execute(&pool)
    .await
    .expect("store a created ref");
    sqlx::query(
        "insert into push_commits (push_id, repository, position, commit_sha)
         values ($1, 'github.com/owner/name', 0, $2)",
    )
    .bind(push_id)
    .bind(COMMIT)
    .execute(&pool)
    .await
    .expect("store an outgoing commit");
    sqlx::query(
        "insert into commit_links (run_id, repository, sender, commit_sha, push_id)
         values ($1, 'github.com/owner/name', 'ci', $2, $3)",
    )
    .bind(run_id)
    .bind(COMMIT)
    .bind(push_id)
    .execute(&pool)
    .await
    .expect("store a link that belongs to a push");
    let bad = sqlx::query(
        "insert into push_commits (push_id, repository, position, commit_sha)
         values ($1, 'github.com/owner/name', 1, 'abc')",
    )
    .bind(push_id)
    .execute(&pool)
    .await;
    assert!(bad.is_err(), "a short object ID is refused");
}

// @verifies REQ-0065: the truncated flag of a push is optional, so pushes stored before it and
// inserts that omit it stay valid.
#[tokio::test]
async fn push_truncated_migration_keeps_pushes_without_the_flag() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PUSH_SCHEMA: i64 = 20_261_217_000_007;
    let insert_push =
        "insert into pushes (repository, sender) values ('github.com/owner/name', 'ci')
         returning id";

    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PUSH_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let earlier: i64 = sqlx::query_scalar(insert_push)
        .fetch_one(&pool)
        .await
        .expect("store a push of the previous release");

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");
    assert!(ledger::database::schema_ready(&pool).await);
    let omitted: i64 = sqlx::query_scalar(insert_push)
        .fetch_one(&pool)
        .await
        .expect("store a push through the old columns");
    let flagged: i64 = sqlx::query_scalar(
        "insert into pushes (repository, sender, truncated)
         values ('github.com/owner/name', 'ci', true) returning id",
    )
    .fetch_one(&pool)
    .await
    .expect("store a truncated push");

    let flags: Vec<(i64, Option<bool>)> =
        sqlx::query_as("select id, truncated from pushes order by id")
            .fetch_all(&pool)
            .await
            .expect("read the flags");
    assert_eq!(
        flags,
        [(earlier, None), (omitted, None), (flagged, Some(true))]
    );
}

// @verifies REQ-0070: the expansion leaves existing data and reads intact and creates no settings.
#[tokio::test]
async fn monitoring_migration_preserves_existing_reads_and_writes() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_MONITORING_SCHEMA: i64 = 20_261_204_000_001;
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_MONITORING_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("insert an existing attestation");
    let latest = async || {
        let rows: Vec<(String, String, Vec<String>, String)> = sqlx::query_as(
            "select id::text, repository, execution_points, overall from attestations order by id",
        )
        .fetch_all(&pool)
        .await
        .expect("read the stored attestations");
        serde_json::to_value(rows).expect("serialize the read result")
    };
    let before = latest().await;

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");

    assert_eq!(latest().await, before);
    let count: i64 = sqlx::query_scalar("select count(*) from repository_monitoring")
        .fetch_one(&pool)
        .await
        .expect("count the stored settings");
    assert_eq!(count, 0);
    insert_attestation(
        &pool,
        &[("id", OTHER_ID), ("repository", "'github.com/owner/other'")],
    )
    .await
    .expect("insert through the existing columns");
    assert_eq!(latest().await.as_array().expect("an array").len(), 2);
}

// @verifies REQ-0077: the expansion leaves inventory reads and writes intact and creates no access.
#[tokio::test]
async fn access_migration_preserves_inventory_and_legacy_writes() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_ACCESS_SCHEMA: i64 = 20_261_207_000_000;
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_ACCESS_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let insert_inventory = async |name: &str| {
        sqlx::query(
            "insert into repository_inventory
                 (platform, host, owner, name, sender, default_branch,
                  archived, fork, first_seen_at, last_seen_at)
             values ('github', 'github.com', 'owner', $1, 'collector', 'main',
                     false, false, now(), now())",
        )
        .bind(name)
        .execute(&pool)
        .await
        .expect("insert inventory through the existing columns");
    };
    insert_inventory("before").await;

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");

    insert_inventory("after").await;
    let repositories: Vec<String> =
        sqlx::query_scalar("select repository from repository_inventory order by name")
            .fetch_all(&pool)
            .await
            .expect("read the inventory");
    assert_eq!(
        repositories,
        ["github.com/owner/after", "github.com/owner/before"]
    );
    let access: i64 = sqlx::query_scalar("select count(*) from repository_access")
        .fetch_one(&pool)
        .await
        .expect("count the stored access");
    assert_eq!(access, 0);
}

// @verifies REQ-0081: the column is additive, old writes leave it unset and new writes keep old reads intact.
#[tokio::test]
async fn visibility_migration_preserves_inventory_and_legacy_writes() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_VISIBILITY_SCHEMA: i64 = 20_261_208_000_000;
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_VISIBILITY_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let insert_inventory = async |name: &str| {
        sqlx::query(
            "insert into repository_inventory
                 (platform, host, owner, name, sender, default_branch,
                  archived, fork, first_seen_at, last_seen_at)
             values ('github', 'github.com', 'owner', $1, 'collector', 'main',
                     false, false, now(), now())",
        )
        .bind(name)
        .execute(&pool)
        .await
        .expect("insert inventory through the existing columns");
    };
    insert_inventory("before").await;

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");

    insert_inventory("after").await;
    let rows: Vec<(String, Option<bool>)> =
        sqlx::query_as("select repository, public from repository_inventory order by name")
            .fetch_all(&pool)
            .await
            .expect("read the inventory");
    assert_eq!(
        rows,
        [
            ("github.com/owner/after".to_string(), None),
            ("github.com/owner/before".to_string(), None)
        ]
    );
}

// @verifies REQ-0081: the ownership file column is additive, so inventory written before it and
// inserts and updates of the previous release stay valid.
#[tokio::test]
async fn ownership_file_migration_preserves_inventory_and_legacy_writes() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_OWNERSHIP_FILE_SCHEMA: i64 = 20_261_222_000_002;
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_OWNERSHIP_FILE_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let insert_inventory = async |name: &str| {
        sqlx::query(
            "insert into repository_inventory
                 (platform, host, owner, name, sender, default_branch,
                  archived, fork, first_seen_at, last_seen_at)
             values ('github', 'github.com', 'owner', $1, 'collector', 'main',
                     false, false, now(), now())",
        )
        .bind(name)
        .execute(&pool)
        .await
        .expect("insert inventory through the existing columns");
    };
    insert_inventory("before").await;

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");

    insert_inventory("after").await;
    sqlx::query(
        "update repository_inventory set default_branch = 'trunk', last_seen_at = now()
         where name = 'before'",
    )
    .execute(&pool)
    .await
    .expect("update inventory through the existing columns");
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "select repository, default_branch, ownership_file
         from repository_inventory order by name",
    )
    .fetch_all(&pool)
    .await
    .expect("read the inventory");
    assert_eq!(
        rows,
        [
            (
                "github.com/owner/after".to_string(),
                "main".to_string(),
                None
            ),
            (
                "github.com/owner/before".to_string(),
                "trunk".to_string(),
                None
            )
        ]
    );
}

// @verifies REQ-0070: the table stores only one valid exception with its note, actor and time.
#[tokio::test]
async fn repository_monitoring_requires_a_mode_and_bounded_note() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let insert = |repository: &'static str, mode: &'static str, note: Option<&str>| {
        sqlx::query_as::<_, (String, String, String, String, bool)>(
            "insert into repository_monitoring (repository, mode, note, set_by, set_by_name, set_at)
             values ($1, $2, $3, '12345', 'Operator', '2026-12-05 10:00:00+00')
             returning mode, note, set_by, set_by_name, set_at = '2026-12-05 10:00:00+00'",
        )
        .bind(repository)
        .bind(mode)
        .bind(note.map(str::to_owned))
        .fetch_one(&pool)
    };
    let note = "é".repeat(1_000);
    assert_eq!(
        insert("github.com/owner/name", "lenient", Some(&note))
            .await
            .expect("store a lenient exception at the note length limit"),
        (
            "lenient".into(),
            note,
            "12345".into(),
            "Operator".into(),
            true
        )
    );
    insert("github.com/owner/other", "ignored", Some("Profile README"))
        .await
        .expect("store an ignored exception for a different repository");

    let duplicate = insert("github.com/owner/name", "ignored", Some("Another mode"))
        .await
        .expect_err("only one row per repository");
    assert!(matches!(duplicate, sqlx::Error::Database(error) if error.is_unique_violation()));

    let long_note = "é".repeat(1_001);
    for (repository, mode, note) in [
        ("owner/invalid", "lenient", Some("Reason")),
        ("github.com/owner/invalid", "full", Some("Reason")),
        ("github.com/owner/invalid", "unknown", Some("Reason")),
        ("github.com/owner/invalid", "lenient", Some("")),
        ("github.com/owner/invalid", "lenient", Some(" \t\n")),
        (
            "github.com/owner/invalid",
            "lenient",
            Some(long_note.as_str()),
        ),
    ] {
        let invalid = insert(repository, mode, note)
            .await
            .expect_err("the row violates a check constraint");
        assert!(matches!(invalid, sqlx::Error::Database(error) if error.is_check_violation()));
    }
    let missing = insert("github.com/owner/invalid", "lenient", None)
        .await
        .expect_err("the note is required");
    assert!(
        matches!(missing, sqlx::Error::Database(error) if error.code().as_deref() == Some("23502"))
    );
}

// @verifies REQ-0005: a missing field is rejected.
#[tokio::test]
async fn missing_fields_are_rejected() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    insert_attestation(&pool, &[])
        .await
        .expect("a valid attestation");

    for (column, _) in ATTESTATION {
        if column == "commit_sha" {
            continue;
        }
        let result = insert_attestation(&pool, &[(column, "null"), ("id", OTHER_ID)]).await;
        assert!(result.is_err(), "{column} is required");
    }
    for (column, _) in RESULT {
        let result = insert_result(&pool, &[(column, "null")]).await;
        assert!(result.is_err(), "{column} is required");
    }
}

// @verifies REQ-0006: a commit must be 40 or 64 hexadecimal characters.
#[tokio::test]
async fn invalid_commits_are_rejected() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;

    for commit in [
        "''".to_string(),
        "'abc123'".to_string(),
        format!("'{}'", "a".repeat(39)),
        format!("'{}'", "a".repeat(41)),
        format!("'{}'", "a".repeat(63)),
        format!("'{}'", "a".repeat(65)),
        format!("'{}'", "g".repeat(40)),
        format!("'{}'", "z".repeat(64)),
    ] {
        let result = insert_attestation(&pool, &[("commit_sha", &commit)]).await;
        assert!(result.is_err(), "{commit} is rejected");
    }
}

// @verifies REQ-0007: the overall status is PASS, FAIL or ERROR.
#[tokio::test]
async fn invalid_overall_statuses_are_rejected() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;

    for (index, overall) in ["PASS", "FAIL", "ERROR"].into_iter().enumerate() {
        let id = format!("'0192f0a0-0000-7000-8000-00000000010{index}'::uuid");
        insert_attestation(&pool, &[("id", &id), ("overall", &format!("'{overall}'"))])
            .await
            .expect("an allowed status");
    }
    for overall in ["", "pass", "NOT_RUN", "WARN", "OK"] {
        let result = insert_attestation(&pool, &[("overall", &format!("'{overall}'"))]).await;
        assert!(result.is_err(), "{overall:?} is rejected");
    }
}

// @verifies REQ-0008: a rule result has a known kind and status.
#[tokio::test]
async fn invalid_rule_result_values_are_rejected() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    insert_attestation(&pool, &[])
        .await
        .expect("a valid attestation");

    for (position, kind) in ["check", "review", "integrity"].into_iter().enumerate() {
        insert_result(
            &pool,
            &[
                ("position", &position.to_string()),
                ("kind", &format!("'{kind}'")),
            ],
        )
        .await
        .expect("an allowed kind");
    }
    for (offset, status) in ["PASS", "FAIL", "ERROR", "NOT_RUN", "WARN"]
        .into_iter()
        .enumerate()
    {
        let position = (10 + offset).to_string();
        insert_result(
            &pool,
            &[("position", &position), ("status", &format!("'{status}'"))],
        )
        .await
        .expect("an allowed status");
    }
    for kind in ["", "CHECK", "lint"] {
        let result =
            insert_result(&pool, &[("position", "99"), ("kind", &format!("'{kind}'"))]).await;
        assert!(result.is_err(), "kind {kind:?} is rejected");
    }
    for status in ["", "pass", "SKIPPED"] {
        let result = insert_result(
            &pool,
            &[("position", "99"), ("status", &format!("'{status}'"))],
        )
        .await;
        assert!(result.is_err(), "status {status:?} is rejected");
    }
}

// @verifies REQ-0009: a rule result belongs to a stored attestation and has a unique position.
#[tokio::test]
async fn rule_results_keep_their_integrity() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    insert_attestation(&pool, &[])
        .await
        .expect("a valid attestation");
    insert_result(&pool, &[]).await.expect("a valid result");

    let orphan = insert_result(&pool, &[("attestation_id", OTHER_ID)]).await;
    let duplicate = insert_result(&pool, &[("rule_id", "'other'")]).await;

    assert!(
        orphan.is_err(),
        "a result without an attestation is rejected"
    );
    assert!(
        duplicate.is_err(),
        "a second result at one position is rejected"
    );
}

// @verifies REQ-0002: the address of the CI run of an attestation is optional and bounded to 1 to
// 2,048 characters by a validated constraint.
#[tokio::test]
async fn the_ci_run_address_of_an_attestation_is_optional_and_bounded() {
    let database = migrated_postgres().await;
    let pool = migrated_pool(&database).await;
    let validated: bool = sqlx::query_scalar(
        "select convalidated from pg_constraint where conname = 'attestations_ci_run_url_check'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the constraint");
    assert!(validated);
    insert_attestation(&pool, &[])
        .await
        .expect("an attestation without an address");
    let longest = format!("'https://ci.example/{}'", "r".repeat(2048 - 19));
    let store = async |id: &str, address: &str| {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into attestations
                 (id, sender, repository, commit_sha, execution_points, overall,
                  schema_version, document, ci_run_url)
             values ('{id}'::uuid, 'ci', 'github.com/owner/name', {SHA1}, array['check'],
                     'PASS', 1, '{{}}'::jsonb, {address})"
        )))
        .execute(&pool)
        .await
    };
    store("0192f0a0-0000-7000-8000-000000000003", &longest)
        .await
        .expect("an address of 2,048 characters");
    for (id, address) in [
        ("0192f0a0-0000-7000-8000-000000000004", "''".to_string()),
        (
            "0192f0a0-0000-7000-8000-000000000005",
            format!("'https://ci.example/{}'", "r".repeat(2049 - 19)),
        ),
    ] {
        assert!(store(id, &address).await.is_err(), "{address} is refused");
    }
}

// @verifies REQ-0001: the column for the address of the CI run is additive: the table is not
// rewritten, and attestations written and read with the columns of the previous release stay valid.
#[tokio::test]
async fn ci_run_address_migration_keeps_the_attestations_of_the_previous_release() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_CI_RUN_URL_SCHEMA: i64 = 20_261_226_000_001;
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_CI_RUN_URL_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    insert_attestation(&pool, &[])
        .await
        .expect("insert an attestation of the previous release");
    let storage = async || -> i64 {
        sqlx::query_scalar("select relfilenode::int8 from pg_class where relname = 'attestations'")
            .fetch_one(&pool)
            .await
            .expect("read the storage of the table")
    };
    let read = async || -> Vec<(String, String, String)> {
        sqlx::query_as("select id::text, repository, overall from attestations order by id")
            .fetch_all(&pool)
            .await
            .expect("read through the columns of the previous release")
    };
    let (stored, before) = (storage().await, read().await);

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");

    assert_eq!(storage().await, stored, "the table is not rewritten");
    assert_eq!(read().await, before);
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("insert through the columns of the previous release");
    let addresses: Vec<Option<String>> =
        sqlx::query_scalar("select ci_run_url from attestations order by id")
            .fetch_all(&pool)
            .await
            .expect("read the addresses");
    assert_eq!(addresses, [None, None]);
}

// @verifies REQ-0001: the identity of a delivery is an additive column of the attestations and the
// push records: rows of the previous release stay valid, and only a present identity is unique.
#[tokio::test]
async fn delivery_identity_migration_keeps_the_records_of_the_previous_release() {
    const MIGRATIONS: Migrator = sqlx::migrate!();
    const PRE_DELIVERY_ID_SCHEMA: i64 = 20_261_230_000_000;
    const PUSH: &str =
        "insert into pushes (repository, sender) values ('github.com/owner/name', 'ci')";
    let database = postgres().await;
    let pool = ledger::database::connect(&database.url)
        .await
        .expect("connect");
    MIGRATIONS
        .run_to(PRE_DELIVERY_ID_SCHEMA, &pool)
        .await
        .expect("apply the preceding schema");
    let attestations = async || -> Vec<(String, String, String)> {
        sqlx::query_as("select id::text, repository, overall from attestations order by id")
            .fetch_all(&pool)
            .await
            .expect("read attestations through the columns of the previous release")
    };
    let pushes = async || -> Vec<(i64, String, String)> {
        sqlx::query_as("select id, repository, sender from pushes order by id")
            .fetch_all(&pool)
            .await
            .expect("read pushes through the columns of the previous release")
    };
    insert_attestation(&pool, &[])
        .await
        .expect("insert an attestation of the previous release");
    sqlx::query(PUSH)
        .execute(&pool)
        .await
        .expect("insert a push of the previous release");
    let before = (attestations().await, pushes().await);

    ledger::database::migrate(&pool)
        .await
        .expect("expand the schema");

    assert_eq!((attestations().await, pushes().await), before);
    insert_attestation(&pool, &[("id", OTHER_ID)])
        .await
        .expect("insert a second attestation through the columns of the previous release");
    sqlx::query(PUSH)
        .execute(&pool)
        .await
        .expect("insert a second push through the columns of the previous release");
    for table in ["attestations", "pushes"] {
        let deliver = async |row: &str| {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "update {table} set delivery_id = '0192f0a0-0000-7000-8000-00000000000d'
                 where id = (select {row}(id::text) from {table})::{}",
                if table == "pushes" { "bigint" } else { "uuid" }
            )))
            .execute(&pool)
            .await
        };
        let first = deliver("min").await.expect("store an identity");
        assert_eq!(first.rows_affected(), 1);
        assert!(
            deliver("max").await.is_err(),
            "{table} refuse a repeated identity"
        );
    }
}
