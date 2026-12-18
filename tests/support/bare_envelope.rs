use serde_json::{Value, json};

use super::envelope::attestation_with_results;

pub fn bare_attestation_envelope(
    repository: &str,
    points: &[&str],
    commit: &str,
    statuses: &[&str],
) -> Value {
    let results: Vec<Value> = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| json!({"id": format!("rule-{index}"), "kind": "check", "status": status}))
        .collect();
    attestation_with_results(repository, points, commit, &results)
}
