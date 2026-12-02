use serde_json::{Value, json};

pub fn attestation_envelope(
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
    json!({
        "sender": "ci",
        "attestation": {
            "schema_version": 1,
            "repository": repository,
            "commit": commit,
            "execution_points": points,
            "overall": "PASS",
            "results": results
        }
    })
}
