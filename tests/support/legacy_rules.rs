use ledger::rule_digest::{RuleDigestInput, RuleKind, rule_digest};
use serde_json::Value;
use sqlx::PgPool;

pub async fn seed_v1_check(pool: &PgPool, rule: &Value, commit: &str) -> String {
    let input = RuleDigestInput {
        source: rule["source"].as_str().unwrap(),
        path: rule["path"].as_str().unwrap(),
        id: rule["id"].as_str().unwrap(),
        version: rule["version"].as_str().unwrap(),
        kind: RuleKind::Check,
        name: rule["name"].as_str(),
        description: rule["description"].as_str(),
        knowledge: None,
    };
    let digest = rule_digest(&input).expect("compute a legacy digest");
    sqlx::query(
        "insert into rule_registrations
             (source, path, id, version, kind, name, description, digest, sender, commit_sha)
         values ($1, $2, $3, $4, 'check', $5, $6, $7, 'ci', $8)",
    )
    .bind(input.source)
    .bind(input.path)
    .bind(input.id)
    .bind(input.version)
    .bind(input.name)
    .bind(input.description)
    .bind(&digest)
    .bind(commit)
    .execute(pool)
    .await
    .expect("seed a legacy rule registration");
    digest
}
