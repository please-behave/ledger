use serde_json::{Value, json};

pub fn attestation_with_results(
    repository: &str,
    points: &[&str],
    commit: &str,
    results: &[Value],
) -> Value {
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
