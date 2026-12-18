use serde_json::{Value, json};
use sqlx::PgPool;

use super::envelope::attestation_with_results;
use super::registered_rules::seed_v2_check;

#[derive(Clone)]
pub struct RegisteredCheck {
    rule: Value,
    digest: String,
}

impl RegisteredCheck {
    pub async fn seed(pool: &PgPool, rule: Value, commit: &str) -> Self {
        let digest = seed_v2_check(pool, &rule, commit).await;
        Self { rule, digest }
    }

    pub fn member(&self, enabled: bool) -> Value {
        let mut member = rule_reference(self.rule(), &self.digest);
        member["enabled"] = json!(enabled);
        member
    }

    pub fn rule(&self) -> &Value {
        &self.rule
    }

    pub fn result(&self, index: usize, status: &str) -> Value {
        check_result(index, status, self.rule(), &self.digest)
    }
}

pub fn attestation_envelope(
    repository: &str,
    points: &[&str],
    commit: &str,
    checks: &[RegisteredCheck],
    statuses: &[&str],
) -> Value {
    assert_eq!(checks.len(), statuses.len());
    let results: Vec<_> = checks
        .iter()
        .zip(statuses)
        .enumerate()
        .map(|(index, (check, status))| check.result(index, status))
        .collect();
    attestation_with_results(repository, points, commit, &results)
}

pub fn check_result(index: usize, status: &str, rule: &Value, digest: &str) -> Value {
    json!({
        "id": format!("rule-{index}"), "kind": "check", "status": status,
        "rule": rule_reference(rule, digest)
    })
}

fn rule_reference(rule: &Value, digest: &str) -> Value {
    json!({
        "source": rule["source"], "path": rule["path"], "id": rule["id"],
        "version": rule["version"], "digest": digest
    })
}
