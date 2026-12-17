use anyhow::{Result, ensure};
use axum::{Router, body, http::Request};
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;

use crate::dataset::{Dataset, Policy, Push, identity};

const RULES: &str = "github.com/benchmark/rules";
const REF: &str = "refs/heads/main";
const INGEST_BUDGET: Duration = Duration::from_millis(100);

/// A write that the benchmark times on its own, with the requests it issues one after the other.
pub struct Operation {
    pub label: String,
    /// The budget of ledger:REQ-0063 for this operation, if it has one.
    pub budget: Option<Duration>,
    pub requests: Vec<(&'static str, Value)>,
}

/// The writes of ledger:REQ-0063 that keep state: the ingest of check attestations, Git-hook runs
/// and push records, which have a budget, and the change of the policies of an owner, which the
/// benchmark reports.
pub fn operations(data: &Dataset, bound: &Policy, results: u32, repeats: usize) -> Vec<Operation> {
    let mut operations = vec![ingest(data, results, repeats)];
    operations.extend(busy_pushes(data, repeats));
    operations.extend([binding_change(bound, repeats), registration(bound, repeats)]);
    operations
}

/// The newest push records of the busy repository, each sent again with fresh commits, so that
/// every one relinks its runs and moves their counts away from the commits they were pushed with,
/// and Git-hook runs of those runs, each counted for the commit of its newest link.
fn busy_pushes(data: &Dataset, repeats: usize) -> Vec<Operation> {
    let Some((repository, _)) = data.busy_commit() else {
        return Vec::new();
    };
    let pushes: Vec<&Push> = data
        .pushes
        .iter()
        .rev()
        .filter(|push| identity(&push.owner, &push.repository) == repository)
        .take(repeats + 1)
        .collect();
    let mut fresh = 0_u64;
    let mut relinks = Vec::new();
    let mut runs = Vec::new();
    for push in &pushes {
        let commits: Vec<Value> = push
            .commits
            .iter()
            .map(|pushed| {
                fresh += 1;
                json!({ "commit": format!("{:040x}", 0xbee5_0000_u64 + fresh),
                        "run_ids": pushed.run_ids })
            })
            .collect();
        let tip = commits
            .last()
            .map_or(Value::Null, |pushed| pushed["commit"].clone());
        relinks.push((
            "/v1/pushes",
            json!({
                "repository": repository, "sender": "benchmark", "truncated": false,
                "commits": commits,
                "ref_updates": [{ "ref": REF, "old": null, "new": tip }]
            }),
        ));
        let run_id = push
            .commits
            .iter()
            .flat_map(|pushed| &pushed.run_ids)
            .next();
        runs.push((
            "/v1/attestations",
            json!({
                "sender": "benchmark",
                "attestation": {
                    "schema_version": 1, "repository": repository, "run_id": run_id,
                    "execution_points": ["pre-commit"], "overall": "FAIL", "results": []
                }
            }),
        ));
    }
    vec![
        Operation {
            label: "ingest of a push record of the busy repository".to_owned(),
            budget: Some(INGEST_BUDGET),
            requests: relinks,
        },
        Operation {
            label: "ingest of a Git-hook run of the busy repository".to_owned(),
            budget: Some(INGEST_BUDGET),
            requests: runs,
        },
    ]
}

/// Check attestations with one passing result for each member of the two bound Rule Sets.
fn ingest(data: &Dataset, results: u32, repeats: usize) -> Operation {
    let results: Vec<Value> = (0..results)
        .map(|number| {
            json!({
                "id": format!("check-{number}"), "kind": "check", "status": "PASS",
                "duration_ms": 100 + number,
                "rule": { "source": RULES, "path": "checks", "id": format!("check-{number}"),
                          "version": "1.0", "digest": "v1:sha256:benchmark" }
            })
        })
        .collect();
    let requests = data
        .repositories
        .iter()
        .take(repeats + 1)
        .enumerate()
        .map(|(number, repository)| {
            let bindings: Vec<Value> = ["set-0", "set-1"]
                .into_iter()
                .map(|id| {
                    json!({ "source": RULES, "path": "sets", "id": id, "version": "1.0",
                            "execution_points": ["check"] })
                })
                .collect();
            let body = json!({
                "sender": "benchmark",
                "attestation": {
                    "schema_version": 1,
                    "repository": identity(&repository.owner, &repository.name),
                    "commit": format!("{:040x}", 0xfeed_0000_u64 + number as u64),
                    "execution_points": ["check"],
                    "overall": "PASS",
                    "results": results,
                    "rule_sets": bindings
                }
            });
            ("/v1/attestations", body)
        })
        .collect();
    Operation {
        label: "ingest of a check attestation".to_owned(),
        budget: Some(INGEST_BUDGET),
        requests,
    }
}

fn binding_change(bound: &Policy, repeats: usize) -> Operation {
    let request = json!({
        "sender": "cockpit",
        "owner": { "platform": "github", "host": "github.com", "owner": bound.owner },
        "policy": { "source": identity(&bound.owner, &bound.repository), "path": ".", "ref": REF },
        "actor": "1", "actor_name": "Benchmark viewer"
    });
    Operation {
        label: format!(
            "policy binding change for all repositories of {}",
            bound.owner
        ),
        budget: None,
        requests: (0..=repeats)
            .map(|number| {
                let route = if number % 2 == 0 {
                    "/v1/policy-bindings/remove"
                } else {
                    "/v1/policy-bindings"
                };
                (route, request.clone())
            })
            .collect(),
    }
}

fn registration(bound: &Policy, repeats: usize) -> Operation {
    let source = identity(&bound.owner, &bound.repository);
    Operation {
        label: format!(
            "policy registration for the repositories of {}",
            bound.owner
        ),
        budget: None,
        requests: (0..=repeats)
            .map(|number| {
                let version = format!("1.{}", 11 + number);
                let body = json!({
                    "sender": source, "ref": REF,
                    "policies": [{
                        "source": source, "path": ".", "version": version,
                        "commit": format!("{:040x}", 0xfeed_u64),
                        "document": {
                            "kind": "please-behave/policy", "format": 2, "version": version,
                            "classes": bound.classes, "assignments": bound.assignments
                        }
                    }]
                });
                ("/v1/policy-registrations", body)
            })
            .collect(),
    }
}

pub async fn send(router: &Router, route: &str, body: &Value) -> Result<()> {
    let response = router
        .clone()
        .oneshot(
            Request::post(route)
                .header("content-type", "application/json")
                .body(body::Body::from(body.to_string()))?,
        )
        .await?;
    ensure!(
        response.status().is_success(),
        "POST {route} returned {}",
        response.status()
    );
    Ok(())
}
