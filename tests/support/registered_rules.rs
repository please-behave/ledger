use ledger::rule_digest::{RuleDigestInput, RuleDigestV2Input, RuleKind, rule_digest_v2};
use serde_json::{Map, Value, json};
use sqlx::PgPool;

/// The scheme 2 digest of a check without a definition or files.
pub fn check_digest(rule: &Value) -> String {
    let empty = Map::new();
    rule_digest_v2(&RuleDigestV2Input {
        metadata: RuleDigestInput {
            source: rule["source"].as_str().unwrap(),
            path: rule["path"].as_str().unwrap(),
            id: rule["id"].as_str().unwrap(),
            version: rule["version"].as_str().unwrap(),
            kind: RuleKind::Check,
            name: rule["name"].as_str(),
            description: rule["description"].as_str(),
            knowledge: None,
        },
        definition: &empty,
        files: &empty,
        shared_files: &empty,
    })
    .expect("compute a digest")
}

pub async fn seed_v2_check(pool: &PgPool, rule: &Value, commit: &str) -> String {
    let digest = check_digest(rule);
    sqlx::query(
        "insert into rule_registrations
             (source, path, id, version, kind, name, description, digest, sender, commit_sha,
              definition, file_manifest)
         values ($1, $2, $3, $4, 'check', $5, $6, $7, 'ci', $8, '{}', $9)",
    )
    .bind(rule["source"].as_str().unwrap())
    .bind(rule["path"].as_str().unwrap())
    .bind(rule["id"].as_str().unwrap())
    .bind(rule["version"].as_str().unwrap())
    .bind(rule["name"].as_str())
    .bind(rule["description"].as_str())
    .bind(&digest)
    .bind(commit)
    .bind(json!({"files": {}, "shared_files": {}}))
    .execute(pool)
    .await
    .expect("seed a rule registration");
    digest
}
