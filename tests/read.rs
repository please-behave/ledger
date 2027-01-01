mod support {
    pub mod bare_envelope;
    pub mod envelope;
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod open_repositories;
    pub mod platform_sync;
    pub mod postgres;
    pub mod read_schema;
    pub mod rebuilt_current_state;
    pub mod registered_checks;
    pub mod registered_rules;
}

use ledger::{database, http};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::bare_envelope::bare_attestation_envelope as envelope;
use support::envelope::attestation_with_results;
use support::http_get::get;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::open_repositories::open_repositories;
use support::platform_sync::{access, inventory_entry, post_sync, sync_now, user};
use support::read_schema::read_validator;
use support::rebuilt_current_state::rebuild_current_state;
use support::registered_checks::{RegisteredCheck, attestation_envelope, check_result};
use support::registered_rules::{check_digest, seed_v2_check};
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn commit(digit: char) -> String {
    digit.to_string().repeat(40)
}

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn start_open_service(pool: PgPool) -> SocketAddr {
    open_repositories(&pool).await;
    start_service(pool).await
}

async fn ingest(address: SocketAddr, envelope: Value) -> String {
    let body = envelope.to_string();
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
            .await
            .expect("the request finishes");
    assert_eq!(status, 201);
    let body: Value = serde_json::from_str(&body).expect("a JSON body");
    body["id"].as_str().expect("the id").to_string()
}

fn pre_commit_report(repository: &str) -> Value {
    let mut report = envelope(repository, &["pre-commit"], COMMIT, &["FAIL"]);
    let attestation = report["attestation"].as_object_mut().unwrap();
    attestation.remove("commit");
    attestation.insert("overall".into(), json!("FAIL"));
    report
}

async fn read(address: SocketAddr, path: &'static str) -> (u16, String) {
    tokio::task::spawn_blocking(move || get(address, path))
        .await
        .expect("the request finishes")
}

async fn read_json(address: SocketAddr, path: String) -> (u16, Value) {
    let (status, body) = tokio::task::spawn_blocking(move || get(address, &path))
        .await
        .expect("the request finishes");
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// The Rule Set compliance without the `first_seen_at` of each entry, which is a time.
async fn compliance(address: SocketAddr, path: String) -> (u16, Value) {
    let (status, mut body) = read_json(address, path).await;
    for entry in body.as_array_mut().into_iter().flatten() {
        let first_seen_at = entry
            .as_object_mut()
            .expect("an entry")
            .remove("first_seen_at");
        assert!(first_seen_at.is_some_and(|time| time.is_string()));
    }
    (status, body)
}

async fn latest(address: SocketAddr) -> Vec<Value> {
    let (status, body) = read_json(address, "/v1/attestations/latest".to_string()).await;
    assert_eq!(status, 200);
    body.as_array().expect("an array").clone()
}

const SET_SOURCE: &str = "github.com/example/sets";
const SET_COMPLIANCE: &str =
    "/v1/rule-sets/compliance?source=github.com%2Fexample%2Fsets&path=.&id=baseline";
const COMPLETED_SETS: &str = "/v1/repositories/completed-rule-sets";
const COMMIT_EVIDENCE: &str = "/v1/repositories/commit-evidence";
const COMMIT_DETAIL: &str = "/v1/commits/detail";
const COMMIT_PUSHES: &str = "/v1/commits/pushes";

async fn commit_evidence(address: SocketAddr, repository: &str, commit: &str) -> Value {
    let (status, body) = read_json(
        address,
        format!("{COMMIT_EVIDENCE}?repository={repository}&commit={commit}"),
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.get("evidence").is_some(), "{body}");
    body["evidence"].clone()
}

async fn record_release(address: SocketAddr, repository: &str, version: &str, commit: &str) {
    let body = json!({
        "repository": repository, "version": version, "commit": commit,
        "sender": "release-ci", "auth_method": "api_key"
    })
    .to_string();
    let (status, receipt) =
        tokio::task::spawn_blocking(move || post(address, "/v1/facts/releases", &body))
            .await
            .expect("release submission finishes");
    assert_eq!(status, 201, "{receipt}");
}

async fn record_link(
    address: SocketAddr,
    repository: &str,
    sender: &str,
    commit: &str,
    run_id: &str,
) {
    let body = json!({
        "repository": repository, "sender": sender, "commit": commit, "run_ids": [run_id]
    })
    .to_string();
    let response = tokio::task::spawn_blocking(move || post(address, "/v1/commit-links", &body))
        .await
        .unwrap();
    assert_eq!(response, (201, String::new()));
}

async fn record_push(address: SocketAddr, repository: &str, commits: &[(&str, &[&str])]) {
    let commits: Vec<Value> = commits
        .iter()
        .map(|(commit, run_ids)| json!({"commit": commit, "run_ids": run_ids}))
        .collect();
    let tip = commits.last().unwrap()["commit"].clone();
    post_push(
        address,
        json!({
            "repository": repository, "sender": "ci", "truncated": false, "commits": commits,
            "ref_updates": [{"ref": "refs/heads/main", "old": null, "new": tip}]
        }),
    )
    .await;
}

async fn post_push(address: SocketAddr, record: Value) {
    let body = record.to_string();
    let response = tokio::task::spawn_blocking(move || post(address, "/v1/pushes", &body))
        .await
        .unwrap();
    assert_eq!(response, (201, String::new()));
}

const DEPLOYMENTS: &str = "/v1/deployments";

async fn register_target(address: SocketAddr, sender: &str, target: &str) {
    let request = json!({"sender": sender, "targets": [{"name": target}]}).to_string();
    let (status, receipt) =
        tokio::task::spawn_blocking(move || post(address, "/v1/target-registrations", &request))
            .await
            .expect("target registration finishes");
    assert_eq!(status, 200, "{receipt}");
}

async fn record_deployment(address: SocketAddr, request: Value) {
    let (status, receipt) = tokio::task::spawn_blocking(move || {
        post(address, "/v1/facts/deployments", &request.to_string())
    })
    .await
    .expect("deployment submission finishes");
    assert_eq!(status, 201, "{receipt}");
}

async fn register_for_compliance(
    address: SocketAddr,
    route: &'static str,
    request: Value,
) -> Value {
    let (status, receipt) =
        tokio::task::spawn_blocking(move || post(address, route, &request.to_string()))
            .await
            .expect("registration finishes");
    assert_eq!(status, 200, "{receipt}");
    let receipt: Value = serde_json::from_str(&receipt).unwrap();
    let outcomes = receipt["outcomes"].as_array().unwrap();
    assert!(
        outcomes
            .iter()
            .all(|outcome| outcome["outcome"] == "created")
    );
    json!(outcomes)
}

fn set_binding(id: &str, version: &str, points: &[&str]) -> Value {
    json!({
        "source": SET_SOURCE, "path": ".", "id": id, "version": version,
        "execution_points": points
    })
}

fn compliance_evidence(
    repository: &str,
    points: &[&str],
    bindings: &[Value],
    checks: &[RegisteredCheck],
    statuses: &[&str],
) -> Value {
    let mut report = attestation_envelope(repository, points, COMMIT, checks, statuses);
    report["attestation"]["rule_sets"] = json!(bindings);
    report
}

fn incomplete_compliance_evidence(baseline: Value, checks: &[RegisteredCheck]) -> Value {
    let mut failure = compliance_evidence(
        "github.com/o/incomplete",
        &["ci", "check"],
        &[baseline],
        &checks[..4],
        &["FAIL", "ERROR", "WARN", "NOT_RUN"],
    );
    let mut unrelated_unregistered_rule = checks[4].rule().clone();
    unrelated_unregistered_rule["path"] = json!(".please/checks/unrelated");
    let mut unregistered_pass = check_result(
        4,
        "PASS",
        &unrelated_unregistered_rule,
        &check_digest(&unrelated_unregistered_rule),
    );
    unregistered_pass["id"] = checks[4].rule()["id"].clone();
    failure["attestation"]["results"]
        .as_array_mut()
        .unwrap()
        .push(unregistered_pass);
    failure
}

async fn seed_checks(pool: &PgPool, rules: &[Value]) -> Vec<String> {
    let mut digests = Vec::with_capacity(rules.len());
    for rule in rules {
        digests.push(seed_v2_check(pool, rule, COMMIT).await);
    }
    digests
}

async fn register_compliance_rules(address: SocketAddr, pool: &PgPool) -> Vec<RegisteredCheck> {
    let mut checks = Vec::new();
    for index in 0..5 {
        let rule = json!({
            "source": "github.com/example/rules", "path": ".please/checks",
            "id": format!("member-{index}"), "version": "1.0", "kind": "check"
        });
        checks.push(RegisteredCheck::seed(pool, rule, COMMIT).await);
    }
    let members: Vec<Value> = checks
        .iter()
        .enumerate()
        .map(|(index, check)| check.member(index != 2))
        .collect();
    let mut registered_sets = Vec::new();
    for (id, version, name, members) in [
        ("baseline", "1.0", Some("Baseline"), &members[..]),
        ("baseline", "2.0", Some("New baseline"), &members[..1]),
        ("secondary", "1.0", None, &members[..1]),
    ] {
        let mut set = json!({
            "source": SET_SOURCE, "path": ".", "id": id, "version": version,
            "definition": {}, "members": members
        });
        if let Some(name) = name {
            set["name"] = json!(name);
        }
        registered_sets.push(set);
    }
    register_for_compliance(
        address,
        "/v1/rule-set-registrations",
        json!({"sender": "ci", "commit": COMMIT, "sets": registered_sets}),
    )
    .await;
    checks
}

async fn releases_and_deployments_carry_commit_evidence(address: SocketAddr) {
    register_target(address, "ci", "production").await;
    for repository in [
        "github.com/o/complete",
        "github.com/o/incomplete",
        "github.com/o/unknown",
    ] {
        record_release(address, repository, "v1", COMMIT).await;
        record_deployment(
            address,
            json!({
                "target": "production", "repository": repository, "version": "v1",
                "sender": "ci", "auth_method": "api_key"
            }),
        )
        .await;
        let (_, releases) =
            read_json(address, format!("/v1/releases?repository={repository}")).await;
        let (_, release) = read_json(
            address,
            format!("/v1/releases/detail?repository={repository}&version=v1"),
        )
        .await;
        assert_eq!(
            release["evidence"],
            commit_evidence(address, repository, COMMIT).await
        );
        let completed = if repository == "github.com/o/complete" {
            json!([
                {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0", "name": "Baseline"},
                {"source": SET_SOURCE, "path": ".", "id": "secondary", "version": "1.0", "name": "secondary"}
            ])
        } else {
            json!([])
        };
        assert_eq!(
            releases[0]["evidence"],
            json!({"overall": release["evidence"]["overall"], "completed_rule_sets": completed})
        );
        let overall = releases[0]["evidence"]["overall"].as_str().unwrap();
        assert_eq!(
            read_json(
                address,
                format!("/v1/releases?repository={repository}&evidence={overall}"),
            )
            .await,
            (200, releases.clone())
        );
        let (status, deployments) =
            read_json(address, format!("{DEPLOYMENTS}?repository={repository}")).await;
        assert_eq!(status, 200);
        assert_eq!(deployments[0]["state"], "evidence");
        assert_eq!(deployments[0]["evidence"], releases[0]["evidence"]);
    }
}

// @verifies REQ-0040, REQ-0041, REQ-0046, REQ-0048, REQ-0055, REQ-0073: the reads share check evidence.
#[tokio::test(flavor = "multi_thread")]
async fn rule_set_compliance_uses_only_the_newest_check_evidence() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let rules = register_compliance_rules(address, &pool).await;
    let baseline = set_binding("baseline", "1.0", &["check"]);
    let secondary = set_binding("secondary", "1.0", &["check"]);
    let unregistered = set_binding("baseline", "9.0", &["check"]);

    for (repository, points, bindings) in [
        (
            "github.com/o/complete",
            &["check", "ci"][..],
            vec![baseline.clone(), baseline.clone(), secondary],
        ),
        (
            "github.com/o/ignored-run",
            &["ci"][..],
            vec![baseline.clone()],
        ),
        (
            "github.com/o/ignored-binding",
            &["check"][..],
            vec![set_binding("baseline", "1.0", &["ci"])],
        ),
        ("github.com/o/unknown", &["check"][..], vec![unregistered]),
        (
            "github.com/o/no-longer-bound",
            &["check"][..],
            vec![baseline.clone()],
        ),
        (
            "github.com/o/incomplete",
            &["check"][..],
            vec![baseline.clone()],
        ),
    ] {
        ingest(
            address,
            compliance_evidence(repository, points, &bindings, &rules, &["PASS"; 5]),
        )
        .await;
    }
    ingest(
        address,
        envelope(
            "github.com/o/no-longer-bound",
            &["check"],
            COMMIT,
            &["PASS"],
        ),
    )
    .await;
    ingest(
        address,
        envelope("github.com/o/complete", &["pre-push"], COMMIT, &["FAIL"]),
    )
    .await;

    ingest(address, incomplete_compliance_evidence(baseline, &rules)).await;

    let disabled = &rules[2];
    let failures: Vec<Value> = rules
        .iter()
        .zip(["FAIL", "ERROR", "WARN", "NOT_RUN", "NOT_RUN"])
        .filter(|(check, _)| check.rule() != disabled.rule())
        .map(|(check, status)| {
            let rule = check.rule();
            json!({
                "source": rule["source"], "path": rule["path"], "id": rule["id"],
                "version": rule["version"], "status": status
            })
        })
        .collect();
    assert_eq!(
        compliance(address, SET_COMPLIANCE.to_string()).await,
        (
            200,
            json!([
                {"repository": "github.com/o/complete", "version": "1.0", "registered": true, "complete": true, "non_passing_members": []},
                {"repository": "github.com/o/incomplete", "version": "1.0", "registered": true, "complete": false, "non_passing_members": failures},
                {"repository": "github.com/o/unknown", "version": "9.0", "registered": false, "complete": false, "non_passing_members": []}
            ])
        )
    );
    assert_eq!(
        read_json(address, COMPLETED_SETS.to_string()).await,
        (
            200,
            json!([{"repository": "github.com/o/complete", "sets": [
                {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0", "name": "Baseline"},
                {"source": SET_SOURCE, "path": ".", "id": "secondary", "version": "1.0", "name": "secondary"}
            ]}])
        )
    );
    assert_eq!(
        commit_evidence(address, "github.com/o/complete", COMMIT).await["rule_sets"],
        json!([
            {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0", "name": "Baseline",
             "registered": true, "complete": true, "non_passing_members": []},
            {"source": SET_SOURCE, "path": ".", "id": "secondary", "version": "1.0", "name": "secondary",
             "registered": true, "complete": true, "non_passing_members": []}
        ])
    );
    assert_eq!(
        commit_evidence(address, "github.com/o/incomplete", COMMIT).await["rule_sets"],
        json!([
            {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0", "name": "Baseline",
             "registered": true, "complete": false, "non_passing_members": failures}
        ])
    );
    assert_eq!(
        commit_evidence(address, "github.com/o/unknown", COMMIT).await["rule_sets"],
        json!([
            {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "9.0", "name": "baseline",
             "registered": false, "complete": false, "non_passing_members": []}
        ])
    );
    releases_and_deployments_carry_commit_evidence(address).await;
    for repository in [
        "github.com/o/no-longer-bound",
        "github.com/o/ignored-binding",
    ] {
        assert_eq!(
            commit_evidence(address, repository, COMMIT).await["rule_sets"],
            json!([])
        );
    }
    assert_eq!(
        commit_evidence(address, "github.com/o/ignored-run", COMMIT).await,
        Value::Null
    );
    assert_eq!(
        read_json(address, SET_COMPLIANCE.replace("baseline", "absent")).await,
        (200, json!([]))
    );
    assert_eq!(
        read_json(address, format!("{SET_COMPLIANCE}&id=duplicate"))
            .await
            .0,
        400
    );
}

// @verifies REQ-0028, REQ-0029, REQ-0040, REQ-0041, REQ-0042, REQ-0075
#[tokio::test(flavor = "multi_thread")]
async fn version_aliases_resolve_in_evidence_and_compliance_orders_versions_numerically() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let rule = |version| {
        json!({
            "source": "github.com/example/rules", "path": ".", "id": "format",
            "version": version, "kind": "check"
        })
    };
    RegisteredCheck::seed(&pool, rule("1.2.1"), COMMIT).await;
    let check = RegisteredCheck::seed(&pool, rule("1.2"), COMMIT).await;
    let mut member = check.member(true);
    member["version"] = json!("1.2.0");
    let sets = ["2.0", "1.10.3", "1.10", "1.9.5"].map(|version| {
        json!({
            "source": SET_SOURCE, "path": ".", "id": "baseline", "version": version,
            "description": "Registered description", "definition": {}, "members": [member]
        })
    });
    register_for_compliance(
        address,
        "/v1/rule-set-registrations",
        json!({
            "sender": "ci", "commit": COMMIT, "sets": sets
        }),
    )
    .await;

    let repository = "github.com/example/consumer";
    let bindings = ["2.0", "1.10.3", "1.10.0", "1.10", "1.9.5"]
        .map(|version| set_binding("baseline", version, &["check"]));
    let mut report = attestation_envelope(repository, &["check"], COMMIT, &[check], &["PASS"]);
    report["attestation"]["results"][0]["rule"]["version"] = json!("1.2.0");
    report["attestation"]["rule_sets"] = json!(bindings);
    let id = ingest(address, report).await;
    let (status, detail) = read_json(address, format!("/v1/attestations/{id}")).await;
    assert_eq!(status, 200);
    assert_eq!(
        detail["results"][0]["verification"],
        json!({"status": "verified"})
    );
    assert_eq!(detail["rule_sets"][2]["version"], "1.10.0");
    assert_eq!(
        detail["rule_sets"][2]["description"],
        "Registered description"
    );

    let versions = |rows: &Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| row["version"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let expected = ["1.9.5", "1.10.0", "1.10.3", "2.0"];
    let (status, compliance) = read_json(address, SET_COMPLIANCE.to_owned()).await;
    assert_eq!(status, 200);
    assert_eq!(versions(&compliance), expected);
    assert!(
        compliance
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["complete"] == true)
    );
    let (status, filtered) = read_json(address, format!("{SET_COMPLIANCE}&version=1.10")).await;
    assert_eq!(status, 200);
    assert_eq!(filtered, json!([compliance[1]]));
    let (status, completed) = read_json(address, COMPLETED_SETS.to_owned()).await;
    assert_eq!(status, 200);
    assert_eq!(versions(&completed[0]["sets"]), expected);
    assert_eq!(
        versions(&commit_evidence(address, repository, COMMIT).await["rule_sets"]),
        expected
    );

    let (status, registry) = read_json(address, "/v1/rules?include_archived=true".to_owned()).await;
    assert_eq!(status, 200);
    assert_eq!(versions(&registry), ["1.2.1"]);
    assert_eq!(registry[0]["archived"], true);
}

// @verifies REQ-0045, REQ-0046: receipt ordering and sender provenance belong to the exact commit.
#[tokio::test(flavor = "multi_thread")]
async fn commit_evidence_selects_the_newest_check_for_the_exact_pair() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let repository = "github.com/example/project";
    let encoded_repository = "github.com%2Fexample%2Fproject";
    let other_commit = "A".repeat(64);
    let first = ingest(address, envelope(repository, &["check"], COMMIT, &[])).await;
    let mut report = envelope(repository, &["ci", "check"], COMMIT, &["FAIL"]);
    report["sender"] = json!(repository);
    report["auth_method"] = json!("github_oidc");
    report["attestation"]["overall"] = json!("FAIL");
    let selected = ingest(address, report.clone()).await;
    let later_id = ingest(address, envelope(repository, &["check"], COMMIT, &[])).await;
    assert!(first < selected && selected < later_id);
    sqlx::query(
        "update attestations set received_at = case when id = $3::uuid
         then '2026-11-24T00:00:00Z'::timestamptz else '2026-11-25T00:00:00Z'::timestamptz end
         where id in ($1::uuid, $2::uuid, $3::uuid)",
    )
    .bind(&first)
    .bind(&selected)
    .bind(&later_id)
    .execute(&pool)
    .await
    .expect("fix receipt times to exercise both ordering keys");
    rebuild_current_state(&pool)
        .await
        .expect("rebuild the current state");

    ingest(address, envelope(repository, &["pre-push"], COMMIT, &[])).await;
    let other = ingest(
        address,
        envelope(repository, &["check"], &other_commit, &[]),
    )
    .await;
    ingest(
        address,
        envelope("other-repository", &["check"], COMMIT, &[]),
    )
    .await;
    assert_eq!(
        commit_evidence(address, encoded_repository, COMMIT).await,
        json!({
            "id": selected, "overall": "FAIL", "received_at": "2026-11-25T00:00:00.000000Z",
            "sender": repository, "auth_method": "github_oidc", "rule_sets": []
        })
    );
    let legacy = commit_evidence(address, encoded_repository, &other_commit).await;
    assert_eq!(legacy["id"], other);
    assert_eq!(legacy.get("auth_method"), Some(&Value::Null));
    assert_eq!(
        commit_evidence(address, encoded_repository, &commit('f')).await,
        Value::Null
    );
    assert_eq!(
        commit_evidence(address, "other-repository", &other_commit).await,
        Value::Null
    );

    for query in [
        format!("repository={encoded_repository}"),
        format!("repository={encoded_repository}&commit=short"),
        format!("repository={encoded_repository}&commit={COMMIT}&commit={COMMIT}"),
        format!("repository={encoded_repository}&commit={COMMIT}&extra=1"),
        format!("repository=%00&commit={COMMIT}"),
    ] {
        assert_eq!(
            read_json(address, format!("{COMMIT_EVIDENCE}?{query}"))
                .await
                .0,
            400
        );
    }
    for unsupported in [json!("anonymous"), Value::Null] {
        report["auth_method"] = unsupported;
        let body = report.to_string();
        let (status, _) =
            tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
                .await
                .expect("ingest finishes");
        assert_eq!(status, 400);
    }
}

// @verifies REQ-0047, REQ-0048: release reads page by receipt and observe late evidence.
#[tokio::test(flavor = "multi_thread")]
async fn release_reads_page_by_receipt_and_show_late_evidence() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let newest_commit = commit('1');
    let repository = "github.com/example/project";
    let history = "/v1/releases?repository=github.com%2Fexample%2Fproject";
    let latest = "/v1/releases/latest";
    let detail = "/v1/releases/detail?repository=github.com%2Fexample%2Fproject&version=v1%2F%2B";
    let cursor = "%7B%22repository%22%3A%22github.com%2Fexample%2Fproject%22%2C%22version%22%3A%22v1%2F%2B%22%7D";

    record_release(address, repository, "v99", COMMIT).await;
    record_release(address, repository, "v0", COMMIT).await;
    record_release(address, repository, "v1/+", &newest_commit).await;
    record_release(address, "github.com/a/another", "v2", COMMIT).await;
    sqlx::query(
        "update release_facts set received_at = case when version = 'v99'
         then '2026-11-24T00:00:00Z'::timestamptz else '2026-11-25T00:00:00Z'::timestamptz end",
    )
    .execute(&pool)
    .await
    .expect("fix receipt times to exercise both ordering keys");
    rebuild_current_state(&pool)
        .await
        .expect("rebuild the current state");

    ingest(
        address,
        envelope("github.com/o/unreleased", &["check"], &newest_commit, &[]),
    )
    .await;
    ingest(address, envelope(repository, &["check"], COMMIT, &[])).await;
    ingest(
        address,
        envelope(repository, &["pre-push"], &newest_commit, &[]),
    )
    .await;
    ingest(address, pre_commit_report(repository)).await;
    let fact = json!({
        "repository": repository, "version": "v1/+", "commit": newest_commit,
        "sender": "release-ci", "auth_method": "api_key",
        "received_at": "2026-11-25T00:00:00.000000Z", "evidence": null
    });
    assert_eq!(
        read(
            address,
            "/v1/releases/detail?repository=github.com%2Fa%2Fanother&version=unknown"
        )
        .await
        .0,
        404
    );
    let mut detailed = fact.clone();
    detailed["verdict"] = json!({
        "state": "not_knowable", "required": null, "met": null, "waived": null, "sets": null
    });
    assert_eq!(read_json(address, detail.into()).await, (200, detailed));
    for path in [latest, history] {
        assert_eq!(
            read_json(
                address,
                format!(
                    "{path}{}limit=1",
                    if path.contains('?') { '&' } else { '?' }
                )
            )
            .await,
            (200, json!([fact]))
        );
    }

    let (status, next) = read_json(address, format!("{latest}?before={cursor}")).await;
    assert_eq!(status, 200);
    assert_eq!(next.as_array().unwrap().len(), 1);
    assert_eq!(next[0]["repository"], "github.com/a/another");
    assert!(next[0].get("evidence").unwrap().is_null());

    let (status, next) = read_json(address, format!("{history}&before={cursor}")).await;
    assert_eq!(status, 200);
    let versions: Vec<_> = next
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["version"].as_str().unwrap())
        .collect();
    assert_eq!(versions, ["v0", "v99"]);
    assert_eq!(
        next[0]["evidence"],
        json!({"overall": "PASS", "completed_rule_sets": []})
    );

    let mut report = envelope(repository, &["check"], &newest_commit, &["FAIL"]);
    report["attestation"]["overall"] = json!("FAIL");
    let evidence_id = ingest(address, report).await;
    let (status, mut release) = read_json(address, detail.into()).await;
    assert_eq!(status, 200);
    assert_eq!(release["evidence"]["id"], evidence_id);
    assert_eq!(
        release["evidence"],
        commit_evidence(address, "github.com%2Fexample%2Fproject", &newest_commit).await
    );
    release["evidence"] = Value::Null;
    assert_eq!(
        release.as_object_mut().unwrap().remove("verdict"),
        Some(json!({
            "state": "not_knowable", "required": null, "met": null, "waived": null, "sets": null
        })),
        "no recorded state of the repository"
    );
    assert_eq!(release, fact);
    for path in [latest, history] {
        let (status, list) = read_json(address, path.into()).await;
        assert_eq!(status, 200);
        assert_eq!(
            list[0]["evidence"],
            json!({"overall": "FAIL", "completed_rule_sets": []})
        );
    }

    assert_eq!(
        read_json(address, "/v1/releases?repository=missing".into()).await,
        (200, json!([]))
    );
    for path in [
        "/v1/releases".into(),
        format!("{history}&limit=0"),
        format!("{history}&limit=201"),
        format!("{history}&limit=1&limit=2"),
        format!("{latest}?before=invalid"),
        format!("{latest}?before={}", cursor.replace("v1%2F%2B", "unknown")),
        format!("/v1/releases?repository=github.com%2Fa%2Fanother&before={cursor}"),
        "/v1/releases/detail?repository=github.com%2Fa%2Fanother&version=%00".into(),
        "/v1/releases/detail?repository=github.com%2Fa%2Fanother&version=v2&extra=1".into(),
    ] {
        assert_eq!(read_json(address, path.clone()).await.0, 400, "{path}");
    }
}

// @verifies REQ-0073: filtering precedes paging and uses the evidence shown in each release.
#[tokio::test]
async fn release_filters_apply_across_pages() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let history = "/v1/releases?repository=github.com%2Fo%2Fproject";
    let latest = "/v1/releases/latest";

    for (repository, version, digit, status) in [
        ("github.com/o/project", "v_1", '1', Some("PASS")),
        ("github.com/o/other", "v_1", '1', None),
        ("github.com/o/other-tools", "v_1", '1', Some("PASS")),
        ("github.com/o/other-excluded", "v_1", '1', Some("PASS")),
        ("github.com/o/project", "v_2", '2', None),
        ("github.com/o/skip-sender", "v_3", '3', Some("PASS")),
        ("github.com/o/skip-search", "v3", '3', Some("PASS")),
        ("github.com/o/project", "v_3", '3', Some("ERROR")),
        ("github.com/o/skip-latest", "v_1", '1', Some("PASS")),
        ("github.com/o/skip-latest", "v_2", '2', Some("FAIL")),
    ] {
        let sha = commit(digit);
        record_release(address, repository, version, &sha).await;
        if let Some(status) = status {
            let mut report = envelope(repository, &["check"], &sha, &[]);
            report["attestation"]["overall"] = json!(status);
            ingest(address, report).await;
        }
    }
    sqlx::query("update release_facts set sender = 'another-ci' where repository = $1")
        .bind("github.com/o/skip-sender")
        .execute(&pool)
        .await
        .unwrap();
    ingest(
        address,
        envelope("github.com/o/other", &["pre-push"], &commit('1'), &[]),
    )
    .await;

    let query = "sender=unknown&sender=release-ci&evidence=PASS&evidence=none\
                 &q=PROJECT%09V_+CI&q=OTHER+V_+CI";
    for (path, expected) in [
        (
            format!("{history}&{query}"),
            [
                ("github.com/o/project", "v_2"),
                ("github.com/o/project", "v_1"),
            ],
        ),
        (
            format!(
                "{latest}?{query}&repository=github.com%2Fo%2Fproject&repository=github.com%2Fo%2Fother&repository=github.com%2Fo%2Fother-tools"
            ),
            // The newest project release has ERROR evidence.
            [
                ("github.com/o/other-tools", "v_1"),
                ("github.com/o/other", "v_1"),
            ],
        ),
    ] {
        let mut next = format!("{path}&limit=1");
        for (repository, version) in expected {
            let (status, page) = read_json(address, next).await;
            assert_eq!(status, 200);
            assert_eq!(page.as_array().unwrap().len(), 1);
            assert_eq!(page[0]["repository"], repository);
            assert_eq!(page[0]["version"], version);
            assert_eq!(page[0]["sender"], "release-ci");
            let evidence = if matches!(
                repository,
                "github.com/o/project" | "github.com/o/other-tools"
            ) && version == "v_1"
            {
                json!({"overall": "PASS", "completed_rule_sets": []})
            } else {
                Value::Null
            };
            assert_eq!(page[0]["evidence"], evidence);
            next = format!(
                "{path}&limit=1&before=%7B%22repository%22%3A%22{repository}%22%2C%22version%22%3A%22{version}%22%7D"
            );
        }
        assert_eq!(read_json(address, next).await, (200, json!([])));
    }

    for query in [
        "repository=github.com%2Fo%2Fskip-latest&evidence=PASS",
        "repository=github.com%2Fo%2Fskip-sender&sender=release-ci",
        "repository=github.com%2Fo%2Fskip-search&q=V_",
        "repository=missing",
    ] {
        assert_eq!(
            read_json(address, format!("{latest}?{query}")).await,
            (200, json!([]))
        );
    }

    let (status, page) = read_json(address, format!("{history}&evidence=ERROR")).await;
    assert_eq!(status, 200);
    assert_eq!(page.as_array().unwrap().len(), 1);
    assert_eq!(page[0]["version"], "v_3");
    assert_eq!(page[0]["evidence"]["overall"], "ERROR");

    let mut report = envelope("github.com/o/project", &["check"], &commit('3'), &[]);
    report["attestation"]["overall"] = json!("FAIL");
    ingest(address, report).await;
    let (status, page) = read_json(
        address,
        format!("{latest}?repository=github.com%2Fo%2Fproject&evidence=FAIL"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(page[0]["version"], "v_3");
    assert_eq!(page[0]["evidence"]["overall"], "FAIL");
}

// @verifies REQ-0073: invalid release filters return 400 on both endpoints.
#[tokio::test]
async fn release_filters_reject_invalid_values() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    let history = "/v1/releases?repository=project";
    let latest = "/v1/releases/latest";

    for path in [format!("{history}&"), format!("{latest}?")] {
        for query in ["evidence=PASS&evidence=pass", "q=+%09%C2%A0", "extra=1"] {
            assert_eq!(read_json(address, format!("{path}{query}")).await.0, 400);
        }
        for (name, value) in [("sender", "ci"), ("evidence", "ERROR"), ("q", "widget")] {
            for invalid in [String::new(), format!("{value}%00"), "%C3%A9".repeat(257)] {
                let query = format!("{name}={value}&{name}={invalid}");
                assert_eq!(read_json(address, format!("{path}{query}")).await.0, 400);
            }
            let query = format!("{name}={value}{}", format!("&{name}={value}").repeat(9));
            assert_eq!(read_json(address, format!("{path}{query}")).await.0, 200);
            assert_eq!(
                read_json(address, format!("{path}{query}&{name}={value}"))
                    .await
                    .0,
                400
            );
        }
    }
    for query in [
        "repository=project&repository=project".into(),
        "repository=project%00".into(),
        format!("repository={}", "%C3%A9".repeat(257)),
    ] {
        assert_eq!(
            read_json(address, format!("/v1/releases?{query}")).await.0,
            400
        );
    }
    for query in [
        "repository=".into(),
        "repository=project&repository=%00".into(),
        format!("repository={}", "%C3%A9".repeat(257)),
        format!("repository=project{}", "&repository=project".repeat(10)),
    ] {
        assert_eq!(read_json(address, format!("{latest}?{query}")).await.0, 400);
    }
}

// @verifies REQ-0073: exceeding the query budget fails the page, so its cursor can be retried.
#[tokio::test]
async fn release_evidence_filter_times_out_without_returning_a_partial_page() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    record_release(address, "github.com/o/project", "v1", COMMIT).await;

    let mut lock = pool.begin().await.unwrap();
    sqlx::query("lock table attestations in access exclusive mode")
        .execute(&mut *lock)
        .await
        .unwrap();
    let path = "/v1/releases?repository=github.com%2Fo%2Fproject&evidence=none";
    assert_eq!(read(address, path).await.0, 503);
    lock.rollback().await.unwrap();

    let (status, page) = read_json(address, path.into()).await;
    assert_eq!(status, 200);
    assert_eq!(page.as_array().unwrap().len(), 1);
    assert_eq!(page[0]["version"], "v1");
    assert_eq!(page[0]["evidence"], Value::Null);
}

async fn assert_deployment_queries_rejected(
    address: SocketAddr,
    filtered: &str,
    other_cursor: &str,
) {
    for query in [
        "limit=0",
        "limit=201",
        "limit=1&limit=2",
        "repository=",
        "repository=%00",
        "before=0",
        "before=invalid",
        "before=9999",
        "extra=1",
    ] {
        assert_eq!(
            read_json(address, format!("{DEPLOYMENTS}?{query}")).await.0,
            400,
            "{query}"
        );
    }
    assert_eq!(
        read_json(address, format!("{filtered}&before={other_cursor}"))
            .await
            .0,
        400
    );
}

// @verifies REQ-0019, REQ-0054, REQ-0055: current deployment pages reflect late releases and evidence.
#[tokio::test(flavor = "multi_thread")]
async fn deployment_read_pages_current_events_and_resolves_references_at_read_time() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    assert_eq!(
        read_json(address, DEPLOYMENTS.into()).await,
        (200, json!([]))
    );

    let repository = "github.com/example/software";
    let filtered = format!("{DEPLOYMENTS}?repository=github.com%2Fexample%2Fsoftware");
    register_target(address, "ci-a", "production").await;
    register_target(address, "ci-b", "production").await;
    register_target(address, "ci-a", "staging").await;
    for (owner, target, subject, key, reference) in [
        ("ci-a", "production", repository, "version", "v2"),
        ("ci-a", "production", repository, "version", "v1"),
        ("ci-b", "production", repository, "commit", COMMIT),
        ("ci-a", "staging", repository, "commit", COMMIT),
        ("ci-a", "production", "github.com/o/other", "version", "v1"),
    ] {
        let mut report = json!({
            "target": target, "repository": subject, "sender": owner, "auth_method": "api_key"
        });
        report[key] = json!(reference);
        record_deployment(address, report).await;
    }
    sqlx::query("update deployment_events set received_at = '2026-11-25T00:00:00Z'")
        .execute(&pool)
        .await
        .expect("tie receipt times");
    rebuild_current_state(&pool)
        .await
        .expect("rebuild the current state");

    // A release of the same version from another repository cannot resolve this one.
    record_release(address, "github.com/o/other", "v1", COMMIT).await;
    let mut report = envelope(repository, &["check"], COMMIT, &["FAIL"]);
    report["attestation"]["overall"] = json!("FAIL");
    ingest(address, report).await;
    ingest(address, envelope(repository, &["ci"], COMMIT, &[])).await;
    let evidence = json!({"overall": "FAIL", "completed_rule_sets": []});

    let (status, list) = read_json(address, filtered.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(list.as_array().unwrap().len(), 3);
    assert_eq!(
        list[0]["target"],
        json!({"owner": "ci-a", "name": "staging"})
    );
    assert_eq!(
        list[1]["target"],
        json!({"owner": "ci-b", "name": "production"})
    );
    assert_eq!(list[1]["reported_commit"], COMMIT);
    assert_eq!(list[1]["version"], Value::Null);
    assert_eq!(list[1]["commit"], COMMIT);
    assert_eq!(list[1]["state"], "evidence");
    assert_eq!(list[1]["evidence"], evidence);
    let pending = &list[2];
    assert_eq!(
        *pending,
        json!({
            "id": pending["id"], "target": {"owner": "ci-a", "name": "production"},
            "repository": repository, "version": "v1", "reported_commit": null, "commit": null,
            "sender": "ci-a", "auth_method": "api_key", "received_at": "2026-11-25T00:00:00.000000Z",
            "state": "release_not_recorded", "evidence": null
        })
    );

    let (status, first) = read_json(address, format!("{DEPLOYMENTS}?limit=1")).await;
    assert_eq!(status, 200);
    assert_eq!(first.as_array().unwrap().len(), 1);
    assert_eq!(first[0]["repository"], "github.com/o/other");
    let other_cursor = first[0]["id"].as_str().unwrap();
    let cursor = list[0]["id"].as_str().unwrap();
    assert_eq!(
        read_json(address, format!("{DEPLOYMENTS}?before={other_cursor}")).await,
        (200, list.clone())
    );
    assert_eq!(
        read_json(address, format!("{filtered}&before={cursor}&limit=2")).await,
        (200, json!([list[1], pending]))
    );
    assert_eq!(
        read_json(
            address,
            format!("{filtered}&before={}", pending["id"].as_str().unwrap())
        )
        .await,
        (200, json!([]))
    );

    assert_deployment_queries_rejected(address, &filtered, other_cursor).await;

    let released_commit = commit('a');
    ingest(
        address,
        envelope("github.com/o/other", &["check"], &released_commit, &[]),
    )
    .await;
    record_release(address, repository, "v1", &released_commit).await;
    let mut resolved = pending.clone();
    resolved["commit"] = json!(released_commit);
    resolved["state"] = json!("no_evidence");
    assert_eq!(
        read_json(
            address,
            format!("{filtered}&before={}", list[1]["id"].as_str().unwrap())
        )
        .await,
        (200, json!([resolved]))
    );
    ingest(
        address,
        envelope(repository, &["check"], &released_commit, &[]),
    )
    .await;
    let (_, updated) = read_json(address, filtered).await;
    resolved["state"] = json!("evidence");
    resolved["evidence"] = json!({"overall": "PASS", "completed_rule_sets": []});
    assert_eq!(updated[2], resolved);

    record_deployment(
        address,
        json!({
            "target": "staging", "repository": repository, "commit": released_commit,
            "sender": "ci-a", "auth_method": "api_key"
        }),
    )
    .await;
    assert_eq!(
        read_json(address, format!("{DEPLOYMENTS}?before={cursor}")).await,
        (200, json!([list[1], resolved]))
    );
    assert_eq!(
        read_json(address, format!("{DEPLOYMENTS}?before={other_cursor}")).await,
        (200, json!([list[1], resolved]))
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from deployment_events")
            .fetch_one(&pool)
            .await
            .expect("count deployment events"),
        6
    );
}

// @verifies REQ-0015: the newest attestation of every repository and execution points, in a stable order.
#[tokio::test(flavor = "multi_thread")]
async fn latest_selects_the_newest_attestation_of_every_combination_in_order() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool).await;
    let (b, a) = ("github.com/o/b", "github.com/o/a");
    ingest(address, envelope(b, &["ci"], &commit('1'), &[])).await;
    ingest(address, envelope(a, &["pre-push", "ci"], &commit('2'), &[])).await;
    ingest(address, envelope(a, &["pre-push"], &commit('3'), &[])).await;
    ingest(address, envelope(a, &["ci"], &commit('4'), &[])).await;
    let newest_b = ingest(address, envelope(b, &["ci"], &commit('5'), &[])).await;
    let newest_a = ingest(address, envelope(a, &["pre-push"], &commit('6'), &[])).await;

    let summaries = latest(address).await;

    let order: Vec<(&str, Vec<&str>, &str)> = summaries
        .iter()
        .map(|summary| {
            (
                summary["repository"].as_str().expect("repository"),
                summary["execution_points"]
                    .as_array()
                    .expect("points")
                    .iter()
                    .map(|point| point.as_str().expect("point"))
                    .collect(),
                summary["commit"].as_str().expect("commit"),
            )
        })
        .collect();
    let (commit4, commit2, commit6, commit5) = (commit('4'), commit('2'), commit('6'), commit('5'));
    assert_eq!(
        order,
        [
            (a, vec!["ci"], commit4.as_str()),
            (a, vec!["pre-push"], commit6.as_str()),
            (a, vec!["pre-push", "ci"], commit2.as_str()),
            (b, vec!["ci"], commit5.as_str()),
        ]
    );
    assert_eq!(summaries[1]["id"], newest_a);
    assert_eq!(summaries[3]["id"], newest_b);
}

// @verifies REQ-0015: runs differing by context are separate combinations, the one without context first, the newest of each wins.
#[tokio::test(flavor = "multi_thread")]
async fn latest_has_one_entry_per_context_combination() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/o/a";
    let with_context = |context: &str, sha: char| {
        let mut body = envelope(repository, &["release"], &commit(sha), &[]);
        body["attestation"]["context"] = json!(context);
        body
    };
    for (context, sha) in [
        ("linux", '1'),
        ("windows", '2'),
        ("macos", '3'),
        ("linux", '4'),
    ] {
        ingest(address, with_context(context, sha)).await;
    }
    ingest(
        address,
        envelope(repository, &["release"], &commit('5'), &[]),
    )
    .await;
    let newest_plain = ingest(
        address,
        envelope(repository, &["release"], &commit('6'), &[]),
    )
    .await;

    let summaries = latest(address).await;

    let seen: Vec<(Option<&str>, &str)> = summaries
        .iter()
        .map(|summary| {
            (
                summary.get("context").and_then(Value::as_str),
                summary["commit"].as_str().expect("commit"),
            )
        })
        .collect();
    let (c6, c4, c3, c2) = (commit('6'), commit('4'), commit('3'), commit('2'));
    assert_eq!(
        seen,
        [
            (None, c6.as_str()),
            (Some("linux"), c4.as_str()),
            (Some("macos"), c3.as_str()),
            (Some("windows"), c2.as_str()),
        ]
    );
    assert_eq!(summaries[0]["id"], newest_plain);
}

// @verifies REQ-0015: nothing stored is an empty list.
#[tokio::test(flavor = "multi_thread")]
async fn latest_is_empty_without_attestations() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;

    assert_eq!(latest(address).await, Vec::<Value>::new());
}

// @verifies REQ-0016: the summary counts WARN and NOT_RUN results.
// @verifies REQ-0020: the summary counts all results.
// @verifies REQ-0017: the attestation has the summary fields and its results in stored order.
#[tokio::test(flavor = "multi_thread")]
async fn counts_and_results_follow_the_stored_attestation() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let statuses = ["WARN", "PASS", "NOT_RUN", "WARN", "FAIL", "NOT_RUN", "WARN"];
    let id = ingest(
        address,
        envelope("github.com/o/r", &["ci"], COMMIT, &statuses),
    )
    .await;

    let summaries = latest(address).await;
    let (status, attestation) = read_json(address, format!("/v1/attestations/{id}")).await;

    assert_eq!(summaries[0]["warn_count"], 3);
    assert_eq!(summaries[0]["not_run_count"], 2);
    assert_eq!(summaries[0]["result_count"], 7);
    assert_eq!(status, 200);
    assert_eq!(attestation["id"], id);
    assert_eq!(attestation["sender"], "ci");
    assert_eq!(attestation["repository"], "github.com/o/r");
    assert_eq!(attestation["commit"], COMMIT);
    assert_eq!(attestation["execution_points"], json!(["ci"]));
    assert_eq!(attestation["overall"], "PASS");
    assert_eq!(attestation["warn_count"], 3);
    assert_eq!(attestation["not_run_count"], 2);
    assert_eq!(attestation["result_count"], 7);
    assert!(
        attestation["received_at"]
            .as_str()
            .is_some_and(|at| at.ends_with('Z'))
    );
    let results: Vec<(&str, &str)> = attestation["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|result| {
            (
                result["id"].as_str().expect("id"),
                result["status"].as_str().expect("status"),
            )
        })
        .collect();
    let expected: Vec<(String, &str)> = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| (format!("rule-{index}"), *status))
        .collect();
    assert_eq!(
        results,
        expected
            .iter()
            .map(|(id, status)| (id.as_str(), *status))
            .collect::<Vec<_>>()
    );
    assert_eq!(attestation["results"][0]["kind"], "check");
}

// @verifies REQ-0042: the detail read returns reported bindings, or an empty array without them.
// @verifies REQ-0061: only matching Rule Set versions contribute their stored descriptions.
#[tokio::test(flavor = "multi_thread")]
async fn attestation_detail_returns_the_stored_rule_set_bindings() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let points = ["check", "pre-push", "ci"];
    let baseline = set_binding("baseline", "2.0", &["pre-push", "check"]);
    let older = set_binding("baseline", "1.0", &["ci"]);
    let unregistered = set_binding("baseline", "3.0", &["ci"]);
    let mut other_path = baseline.clone();
    other_path["path"] = json!("bundles/baseline");
    let bindings = json!([baseline, older, unregistered, other_path, baseline]);
    let description = "Résumé <baseline> & checks\n".repeat(100);
    register_for_compliance(
        address,
        "/v1/rule-set-registrations",
        json!({"sender": "ci", "commit": COMMIT, "sets": [
            {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0", "definition": {}, "members": []},
            {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "2.0", "definition": {}, "members": [],
             "description": description}
        ]}),
    )
    .await;
    let mut bound = envelope("github.com/o/bound", &points, COMMIT, &["PASS"]);
    bound["attestation"]["rule_sets"] = bindings.clone();
    let mut enriched = bindings;
    enriched[0]["description"] = json!(description);
    enriched[4]["description"] = json!(description);
    let unbound = envelope("github.com/o/unbound", &points, COMMIT, &["PASS"]);
    let schema: Value = serde_json::from_str(include_str!(
        "../why/contracts/read/attestation.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::draft202012::new(&schema).unwrap();

    for (report, expected) in [(bound, enriched), (unbound, json!([]))] {
        let id = ingest(address, report).await;
        let (status, attestation) = read_json(address, format!("/v1/attestations/{id}")).await;
        assert_eq!(status, 200);
        assert_eq!(attestation["rule_sets"], expected);
        validator.validate(&attestation).unwrap();
    }

    assert!(
        latest(address)
            .await
            .iter()
            .all(|summary| summary.get("rule_sets").is_none())
    );
}

// @verifies REQ-0032: the detail read returns stored identities with optional versions.
#[tokio::test(flavor = "multi_thread")]
async fn results_return_the_stored_rule_identity_when_present() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let mut report = envelope("github.com/o/r", &["ci"], COMMIT, &["PASS"; 3]);
    let identity =
        json!({"source": "example.org/Org/Rules", "path": "rules/é & #", "id": "Check<1>"});
    let mut versioned_identity = identity.clone();
    versioned_identity["version"] = json!("0.12");
    report["attestation"]["results"][0]["rule"] = versioned_identity.clone();
    report["attestation"]["results"][0]["rule"]["digest"] = json!("reported-digest");
    report["attestation"]["results"][1]["rule"] = identity.clone();
    let id = ingest(address, report).await;

    let (status, attestation) = read_json(address, format!("/v1/attestations/{id}")).await;

    assert_eq!(status, 200);
    let results = attestation["results"].as_array().expect("results");
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["id"], "rule-0");
    assert_eq!(results[0]["rule"], versioned_identity);
    assert_eq!(results[1]["rule"], identity);
    assert!(results[2].get("rule").is_none());
}

// @verifies REQ-0028: a later registration resolves results against the full identity and version.
// @verifies REQ-0031: the registered name is optional and independent of verification.
// @verifies REQ-0061: the same version match supplies an optional stored description.
#[tokio::test(flavor = "multi_thread")]
async fn verification_reflects_a_registration_that_arrives_after_ingest() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let vectors: Value =
        serde_json::from_str(include_str!("../why/contracts/rule-digest/vectors-v2.json")).unwrap();
    let unnamed = &vectors[0]["input"];
    let named = &vectors[1]["input"];
    let variants = [
        ("digest", "v2:sha256:different"),
        ("source", "github.com/example/other"),
        ("path", ".please/checks/other"),
        ("id", "other"),
        ("version", "1.1"),
    ];
    let mut unregistered_report =
        envelope("github.com/example/consumer", &["ci"], COMMIT, &["PASS"; 9]);
    let results = unregistered_report["attestation"]["results"]
        .as_array_mut()
        .unwrap();
    let named_digest = vectors[1]["digest"].as_str().unwrap();
    results[0] = check_result(0, "PASS", named, named_digest);
    for (index, (field, value)) in (1..).zip(variants) {
        results[index] = check_result(index, "PASS", named, named_digest);
        results[index]["rule"][field] = json!(value);
    }
    results[6]["rule"] = json!({
        "source": named["source"],
        "path": named["path"],
        "id": named["id"],
    });
    results[8] = check_result(8, "PASS", unnamed, vectors[0]["digest"].as_str().unwrap());
    let id = ingest(address, unregistered_report).await;

    let (status, mut before) = read_json(address, format!("/v1/attestations/{id}")).await;
    assert_eq!(status, 200);
    let unregistered = json!({"status": "unverified", "reason": "unregistered"});
    for result in before["results"].as_array().unwrap() {
        assert_eq!(result["verification"], unregistered);
        assert!(result.get("name").is_none());
        assert!(result.get("description").is_none());
    }

    let request =
        json!({"sender": "catalog-ci", "commit": COMMIT, "rules": [unnamed, named]}).to_string();
    let (status, receipt) =
        tokio::task::spawn_blocking(move || post(address, "/v1/rule-registrations", &request))
            .await
            .expect("the request finishes");
    assert_eq!(status, 200, "{receipt}");
    let receipt: Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(
        receipt["outcomes"],
        json!([
            {"outcome": "created", "digest": vectors[0]["digest"]},
            {"outcome": "created", "digest": vectors[1]["digest"]},
        ])
    );

    let (status, after) = read_json(address, format!("/v1/attestations/{id}")).await;
    assert_eq!(status, 200);
    before["results"][0]["verification"] = json!({"status": "verified"});
    before["results"][0]["name"] = named["name"].clone();
    before["results"][0]["description"] = named["description"].clone();
    before["results"][1]["verification"] = json!({"status": "unverified", "reason": "mismatch"});
    before["results"][1]["name"] = named["name"].clone();
    before["results"][1]["description"] = named["description"].clone();
    before["results"][8]["verification"] = json!({"status": "verified"});
    assert_eq!(after, before);
    let schema: Value = serde_json::from_str(include_str!(
        "../why/contracts/read/attestation.schema.json"
    ))
    .unwrap();
    jsonschema::draft202012::new(&schema)
        .unwrap()
        .validate(&after)
        .unwrap();
}

// @verifies REQ-0016, REQ-0020: an attestation without results has zero counts and an empty result list.
// @verifies REQ-0017: its results are an empty list.
#[tokio::test(flavor = "multi_thread")]
async fn an_attestation_without_results_has_zero_counts() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let id = ingest(address, envelope("github.com/o/r", &["ci"], COMMIT, &[])).await;

    let summaries = latest(address).await;
    let (status, attestation) = read_json(address, format!("/v1/attestations/{id}")).await;

    assert_eq!(summaries[0]["warn_count"], 0);
    assert_eq!(summaries[0]["not_run_count"], 0);
    assert_eq!(summaries[0]["result_count"], 0);
    assert_eq!(status, 200);
    assert_eq!(attestation["result_count"], 0);
    assert_eq!(attestation["results"], json!([]));
}

// @verifies REQ-0018: an unknown identifier is 404 and a malformed one is 400.
#[tokio::test(flavor = "multi_thread")]
async fn unknown_and_malformed_identifiers_are_told_apart() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    ingest(address, envelope("github.com/o/r", &["ci"], COMMIT, &[])).await;

    let (unknown, _) = read(
        address,
        "/v1/attestations/0190a8c2-0000-7000-8000-000000000000",
    )
    .await;
    let (malformed, _) = read(address, "/v1/attestations/not-a-uuid").await;

    assert_eq!(unknown, 404);
    assert_eq!(malformed, 400);
}

// @verifies REQ-0019: reading, the history included, leaves the stored data as it was.
#[tokio::test(flavor = "multi_thread")]
async fn reading_changes_nothing() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let id = ingest(
        address,
        envelope("github.com/o/r", &["ci"], COMMIT, &["WARN"]),
    )
    .await;
    let snapshot = || async {
        let attestations: Vec<String> =
            sqlx::query_scalar("select attestations::text from attestations order by id")
                .fetch_all(&pool)
                .await
                .expect("read the attestations");
        let results: Vec<String> = sqlx::query_scalar(
            "select attestation_results::text from attestation_results order by attestation_id, position",
        )
        .fetch_all(&pool)
        .await
        .expect("read the results");
        (attestations, results)
    };
    let before = snapshot().await;

    latest(address).await;
    read_json(address, format!("/v1/attestations/{id}")).await;
    read(address, "/v1/attestations/not-a-uuid").await;
    read_json(address, "/v1/attestations".to_string()).await;
    read(address, "/v1/attestations?limit=0").await;

    assert_eq!(snapshot().await, before);
}

const SMALLEST: &str = "00000000-0000-0000-0000-000000000000";
const GREATEST: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";

fn sequential_id(number: i64) -> String {
    format!("0190a8c2-0000-7000-8000-{number:012x}")
}

async fn insert_sequential(pool: &PgPool, count: i64) {
    sqlx::query(
        "insert into attestations \
         (id, received_at, sender, repository, commit_sha, execution_points, overall, schema_version, document, repository_id) \
         select ('0190a8c2-0000-7000-8000-' || lpad(to_hex(n), 12, '0'))::uuid, \
                timestamptz '2026-01-01 00:00:00+00', 'ci', 'github.com/o/r', $1, array['ci'], 'PASS', 1, '{}'::jsonb, \
                identify_repository('github.com/o/r') \
         from generate_series(1, $2::bigint) n",
    )
    .bind(commit('a'))
    .bind(count)
    .execute(pool)
    .await
    .expect("insert the attestations");
}

async fn history_ids(address: SocketAddr, query: &str) -> Vec<String> {
    let (status, body) = read_json(address, format!("/v1/attestations{query}")).await;
    assert_eq!(status, 200);
    body.as_array()
        .expect("an array")
        .iter()
        .map(|summary| summary["id"].as_str().expect("id").to_string())
        .collect()
}

// @verifies REQ-0021: all attestations, newest first, even when they were received at the same instant.
#[tokio::test(flavor = "multi_thread")]
async fn history_orders_by_identifier_from_greatest_to_smallest() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    insert_sequential(&pool, 5).await;

    let ids = history_ids(address, "").await;

    let expected: Vec<String> = (1..=5).rev().map(sequential_id).collect();
    assert_eq!(ids, expected);
}

// @verifies REQ-0021: the summary is the one of the latest read.
#[tokio::test(flavor = "multi_thread")]
async fn history_returns_the_summaries_of_the_latest_read() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    ingest(
        address,
        envelope("github.com/o/r", &["ci"], COMMIT, &["WARN", "PASS"]),
    )
    .await;

    let (_, history) = read_json(address, "/v1/attestations".to_string()).await;

    assert_eq!(history, Value::Array(latest(address).await));
}

// @verifies REQ-0021: nothing stored is an empty list.
#[tokio::test(flavor = "multi_thread")]
async fn history_is_empty_without_attestations() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;

    assert_eq!(history_ids(address, "").await, Vec::<String>::new());
}

// @verifies REQ-0021: the default limit is 100 and the greatest limit is 200.
#[tokio::test(flavor = "multi_thread")]
async fn history_defaults_to_100_and_allows_at_most_200() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    insert_sequential(&pool, 250).await;

    assert_eq!(history_ids(address, "").await.len(), 100);
    assert_eq!(history_ids(address, "?limit=1").await.len(), 1);
    assert_eq!(history_ids(address, "?limit=200").await.len(), 200);
}

// @verifies REQ-0021: `before` excludes the given identifier and everything above it.
#[tokio::test(flavor = "multi_thread")]
async fn history_before_returns_only_smaller_identifiers() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    insert_sequential(&pool, 5).await;

    let stored = history_ids(address, &format!("?before={}", sequential_id(3))).await;
    let unknown = history_ids(address, "?before=0190a8c2-0000-7000-8000-0000000000ff").await;
    let smallest = history_ids(address, &format!("?before={SMALLEST}")).await;
    let greatest = history_ids(address, &format!("?before={GREATEST}")).await;

    assert_eq!(stored, [sequential_id(2), sequential_id(1)]);
    assert_eq!(unknown.len(), 5);
    assert_eq!(smallest, Vec::<String>::new());
    assert_eq!(greatest.len(), 5);
}

// @verifies REQ-0021: pages read in sequence return every attestation exactly once, even with arrivals between reads.
#[tokio::test(flavor = "multi_thread")]
async fn history_pages_return_every_attestation_once() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    insert_sequential(&pool, 7).await;

    let mut seen = Vec::new();
    let mut before = String::new();
    loop {
        let page = history_ids(address, &format!("?limit=3{before}")).await;
        seen.extend(page.clone());
        ingest(address, envelope("github.com/o/r", &["ci"], COMMIT, &[])).await;
        if page.len() < 3 {
            break;
        }
        before = format!("&before={}", page.last().expect("a last identifier"));
    }

    let expected: Vec<String> = (1..=7).rev().map(sequential_id).collect();
    assert_eq!(seen, expected);
}

// @verifies REQ-0014, REQ-0021: a late attestation takes the place of its receipt time in the history, and pages read meanwhile neither skip nor repeat an attestation.
#[tokio::test(flavor = "multi_thread")]
async fn history_pages_stay_in_order_while_older_attestations_arrive() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let now = sync_now();
    let deliver = |minutes: i64| {
        let mut body = envelope("github.com/o/r", &["ci"], COMMIT, &[]);
        body["received_at"] = json!(now - chrono::TimeDelta::minutes(minutes));
        ingest(address, body)
    };
    let mut stored = Vec::new();
    for minutes in [50, 40, 30, 20, 10] {
        stored.insert(0, deliver(minutes).await);
    }

    let mut read = history_ids(address, "?limit=2").await;
    deliver(15).await;
    let between = deliver(35).await;
    let cursor = read.last().expect("a last identifier").clone();
    read.extend(history_ids(address, &format!("?limit=200&before={cursor}")).await);

    stored.insert(3, between);
    assert_eq!(read, stored);
    let (status, history) = read_json(address, "/v1/attestations".to_owned()).await;
    assert_eq!(status, 200);
    let times: Vec<&str> = history
        .as_array()
        .expect("an array")
        .iter()
        .map(|summary| summary["received_at"].as_str().expect("a time"))
        .collect();
    assert_eq!(times.len(), 7);
    assert!(
        times.is_sorted_by(|newer, older| newer > older),
        "{times:?}"
    );
}

// @verifies REQ-0119: a push record that arrives late follows the records received after it.
#[tokio::test(flavor = "multi_thread")]
async fn commit_pushes_order_a_late_record_by_its_receipt_time() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    ingest(address, envelope("github.com/o/r", &["ci"], COMMIT, &[])).await;
    let now = sync_now();
    for (sender, minutes) in [("newest", 10), ("oldest", 30), ("middle", 20)] {
        post_push(
            address,
            json!({
                "repository": "github.com/o/r", "sender": sender, "truncated": false,
                "received_at": now - chrono::TimeDelta::minutes(minutes),
                "commits": [{"commit": COMMIT, "run_ids": []}],
                "ref_updates": [{"ref": "refs/heads/main", "old": null, "new": COMMIT}]
            }),
        )
        .await;
    }

    let path = format!("{COMMIT_PUSHES}?repository=github.com%2Fo%2Fr&commit={COMMIT}");
    let (status, records) = read_json(address, path).await;

    assert_eq!(status, 200, "{records}");
    let senders: Vec<&Value> = records
        .as_array()
        .expect("an array")
        .iter()
        .map(|record| &record["sender"])
        .collect();
    assert_eq!(senders, ["newest", "middle", "oldest"]);
}

// @verifies REQ-0049, REQ-0117: filter by the identity, ignoring case, before taking each page.
#[tokio::test(flavor = "multi_thread")]
async fn history_pages_only_through_the_requested_repository() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let oldest = ingest(address, envelope(repository, &["ci"], COMMIT, &[])).await;
    ingest(
        address,
        envelope("github.com/owner/project-tools", &["ci"], COMMIT, &[]),
    )
    .await;
    let middle = ingest(address, pre_commit_report(repository)).await;
    let newest = ingest(address, envelope(repository, &["ci"], COMMIT, &[])).await;
    ingest(
        address,
        envelope("github.com/other/project", &["ci"], COMMIT, &[]),
    )
    .await;

    let query = "?repository=github.com%2Fowner%2Fproject&limit=2";
    let all = [newest, middle, oldest];
    let first = history_ids(address, query).await;
    assert_eq!(first, &all[..2]);

    let next = history_ids(address, &format!("{query}&before={}", first[1])).await;
    assert_eq!(next, &all[2..]);
    assert_eq!(
        history_ids(address, "?repository=github.com/owner/Project").await,
        all
    );
    assert_eq!(
        history_ids(address, "?repository=github.com/owner/missing").await,
        Vec::<String>::new()
    );
}

// @verifies REQ-0068: OR within each filter, AND across filters, before taking each page.
#[tokio::test]
async fn history_filters_apply_across_pages() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;

    let mut ids = Vec::new();
    for (repository, sender, overall, points) in [
        (
            "github.com/o/widget",
            "Release_Ops",
            "PASS",
            &["check", "custom"][..],
        ),
        (
            "github.com/o/widget",
            "Release_Ops",
            "ERROR",
            &["custom"][..],
        ),
        ("github.com/o/build", "CI", "FAIL", &["pre-push"][..]),
        (
            "github.com/o/widget-tools",
            "Third_Ops",
            "PASS",
            &["custom"][..],
        ),
        (
            "github.com/o/widget-tools",
            "Release_Ops",
            "FAIL",
            &["custom", "pre-push"][..],
        ),
        ("github.com/o/widget", "Release_Ops", "PASS", &["check"][..]),
        (
            "github.com/o/unrelated",
            "Release_Ops",
            "PASS",
            &["custom"][..],
        ),
        ("github.com/o/widget", "ReleaseOps", "PASS", &["custom"][..]),
    ] {
        let mut report = envelope(repository, points, COMMIT, &[]);
        report["sender"] = json!(sender);
        report["attestation"]["overall"] = json!(overall);
        ids.push(ingest(address, report).await);
    }

    let query = "?sender=Release_Ops&sender=CI&sender=ReleaseOps&overall=PASS&overall=FAIL\
                 &execution_point=custom&execution_point=pre-push\
                 &q=WIDGET%09%5FOPS&q=build+ci&limit=2";
    let first = history_ids(address, query).await;
    assert_eq!(first, [ids[4].as_str(), ids[2].as_str()]);

    let mut report = envelope("github.com/o/widget", &["custom"], COMMIT, &[]);
    report["sender"] = json!("Release_Ops");
    let arrival = ingest(address, report).await;

    let next = history_ids(address, &format!("{query}&before={}", first[1])).await;
    assert_eq!(next, [ids[0].as_str()]);
    assert_eq!(
        history_ids(
            address,
            &format!("{query}&repository=github.com%2Fo%2Fwidget")
        )
        .await,
        [arrival.as_str(), ids[0].as_str()]
    );
    assert_eq!(
        history_ids(address, "?sender=unknown&execution_point=unknown").await,
        Vec::<String>::new()
    );
}

// @verifies REQ-0068: invalid filter values return 400, including within a repeated filter.
#[tokio::test]
async fn history_filters_reject_invalid_values() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    for query in [
        "overall=PASS&overall=unknown",
        "overall=pass",
        "overall=WARN",
        "q=+%09%C2%A0",
    ] {
        assert_eq!(
            read_json(address, format!("/v1/attestations?{query}"))
                .await
                .0,
            400,
            "{query}"
        );
    }
    for (name, value) in [
        ("sender", "ci"),
        ("overall", "PASS"),
        ("execution_point", "custom"),
        ("q", "widget"),
    ] {
        for invalid in [String::new(), format!("{value}%00"), "%C3%A9".repeat(257)] {
            let query = format!("{name}={value}&{name}={invalid}");
            assert_eq!(
                read_json(address, format!("/v1/attestations?{query}"))
                    .await
                    .0,
                400,
                "{query}"
            );
        }
        let query = format!("?{name}={value}{}", format!("&{name}={value}").repeat(9));
        assert_eq!(history_ids(address, &query).await, Vec::<String>::new());
        assert_eq!(
            read_json(address, format!("/v1/attestations{query}&{name}={value}"))
                .await
                .0,
            400
        );
    }
    let max_value = "%C3%A9".repeat(256);
    assert_eq!(
        history_ids(address, &format!("?q={max_value}")).await,
        Vec::<String>::new()
    );
}

// @verifies REQ-0017, REQ-0021, REQ-0064: report fields are returned when present.
#[tokio::test(flavor = "multi_thread")]
async fn attestation_reads_return_the_reported_commit_and_agent() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let old = ingest(address, envelope(repository, &["check"], COMMIT, &[])).await;
    let mut reported = pre_commit_report(repository);
    let agent = " Agent é ";
    reported["attestation"]["agent"] = json!(agent);
    let hook = ingest(address, reported).await;

    let detail_schema: Value = serde_json::from_str(include_str!(
        "../why/contracts/read/attestation.schema.json"
    ))
    .unwrap();
    let history_schema: Value =
        serde_json::from_str(include_str!("../why/contracts/read/history.schema.json")).unwrap();
    let detail = jsonschema::draft202012::new(&detail_schema).unwrap();
    let schema = |text: &str| -> Value { serde_json::from_str(text).unwrap() };
    let registry = jsonschema::Registry::new()
        .add(
            "https://ledger.example/attestation.schema.json",
            detail_schema,
        )
        .unwrap()
        .add(
            "https://ledger.example/policy-summary.schema.json",
            schema(include_str!(
                "../why/contracts/read/policy-summary.schema.json"
            )),
        )
        .unwrap()
        .add(
            "https://ledger.example/ingest/platform-sync.schema.json",
            schema(include_str!(
                "../why/contracts/ingest/platform-sync.schema.json"
            )),
        )
        .unwrap()
        .add(
            "https://ledger.example/policy-registrations.schema.json",
            schema(include_str!(
                "../why/contracts/read/policy-registrations.schema.json"
            )),
        )
        .unwrap()
        .add(
            "https://ledger.example/ingest/rule-set-registration.schema.json",
            schema(include_str!(
                "../why/contracts/ingest/rule-set-registration.schema.json"
            )),
        )
        .unwrap()
        .add(
            "https://ledger.example/ingest/policy-registration-receipt.schema.json",
            schema(include_str!(
                "../why/contracts/ingest/policy-registration-receipt.schema.json"
            )),
        )
        .unwrap()
        .add(
            "https://ledger.example/rule.schema.json",
            schema(include_str!("../why/contracts/read/rule.schema.json")),
        )
        .unwrap()
        .add(
            "https://ledger.example/rules.schema.json",
            schema(include_str!("../why/contracts/read/rules.schema.json")),
        )
        .unwrap()
        .prepare()
        .unwrap();
    let history = jsonschema::draft202012::options()
        .with_base_uri("https://ledger.example/history.schema.json")
        .with_registry(&registry)
        .build(&history_schema)
        .unwrap();
    let (status, page) = read_json(address, "/v1/attestations".into()).await;
    assert_eq!(status, 200);
    history.validate(&page).unwrap();
    assert_eq!(page.as_array().unwrap().len(), 2);

    for (summary, id, commit, agent) in [
        (&page[0], hook, None, Some(json!(agent))),
        (&page[1], old, Some(json!(COMMIT)), None),
    ] {
        assert_eq!(summary["id"], id);
        let (status, attestation) = read_json(address, format!("/v1/attestations/{id}")).await;
        assert_eq!(status, 200);
        detail.validate(&attestation).unwrap();
        for response in [summary, &attestation] {
            assert_eq!(response.get("commit"), commit.as_ref());
            assert_eq!(response.get("agent"), agent.as_ref());
        }
    }
}

// @verifies REQ-0064, REQ-0068: every attestation read returns the context when present, and the filter selects by it.
#[tokio::test(flavor = "multi_thread")]
async fn attestation_reads_return_and_filter_by_context() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let mut linux = envelope(repository, &["check"], COMMIT, &[]);
    linux["attestation"]["context"] = json!(" <b>linux</b> é ");
    let mut windows = envelope(repository, &["check"], COMMIT, &[]);
    windows["attestation"]["context"] = json!("windows");
    let linux = ingest(address, linux).await;
    let windows = ingest(address, windows).await;
    let plain = ingest(address, envelope(repository, &["check"], COMMIT, &[])).await;

    let context = |id: &str, body: &Value| (id.to_owned(), body.get("context").cloned());
    let (_, page) = read_json(address, "/v1/attestations".into()).await;
    let mut seen = vec![
        context(&plain, &page[0]),
        context(&windows, &page[1]),
        context(&linux, &page[2]),
    ];
    for id in [&linux, &windows, &plain] {
        let (_, detail) = read_json(address, format!("/v1/attestations/{id}")).await;
        seen.push(context(id, &detail));
    }
    let (_, detail) = read_json(
        address,
        format!("{COMMIT_DETAIL}?repository={repository}&commit={COMMIT}"),
    )
    .await;
    for entry in detail.as_array().unwrap() {
        seen.push(context(entry["id"].as_str().unwrap(), entry));
    }
    let expected = |id: &String| match id {
        id if *id == linux => Some(json!(" <b>linux</b> é ")),
        id if *id == windows => Some(json!("windows")),
        _ => None,
    };
    assert_eq!(seen.len(), 9);
    for (id, context) in seen {
        assert_eq!(context, expected(&id), "{id}");
    }
    let latest = latest(address).await;
    assert_eq!(latest.len(), 3);
    for entry in &latest {
        assert_eq!(
            entry.get("context"),
            expected(&entry["id"].as_str().unwrap().to_owned()).as_ref()
        );
    }

    let all = history_ids(
        address,
        "?context=windows&context=%20%3Cb%3Elinux%3C%2Fb%3E%20%C3%A9%20",
    )
    .await;
    assert_eq!(all, [windows.as_str(), linux.as_str()]);
    assert_eq!(
        history_ids(address, "?context=windows&limit=1").await,
        [windows.as_str()]
    );
    assert_eq!(
        history_ids(address, "?context=windows&sender=other").await,
        Vec::<String>::new()
    );
    assert_eq!(
        history_ids(address, "?context=Windows").await,
        Vec::<String>::new()
    );
    let page = history_ids(
        address,
        "?context=windows&context=%20%3Cb%3Elinux%3C%2Fb%3E%20%C3%A9%20&limit=1",
    )
    .await;
    let next = history_ids(
        address,
        &format!(
            "?context=windows&context=%20%3Cb%3Elinux%3C%2Fb%3E%20%C3%A9%20&before={}",
            page[0]
        ),
    )
    .await;
    assert_eq!(next, [linux.as_str()]);
}

// @verifies REQ-0068: invalid context filters return 400.
#[tokio::test]
async fn context_filter_rejects_invalid_values() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    for invalid in [String::new(), "a%00".to_owned(), "%C3%A9".repeat(257)] {
        let path = format!("/v1/attestations?context=linux&context={invalid}");
        assert_eq!(read_json(address, path).await.0, 400, "{invalid}");
    }
    let query = format!("?context=linux{}", "&context=linux".repeat(9));
    assert_eq!(history_ids(address, &query).await, Vec::<String>::new());
    let path = format!("/v1/attestations{query}&context=linux");
    assert_eq!(read_json(address, path).await.0, 400);
}

// @verifies REQ-0074: the context changes neither evidence nor the repository overview.
#[tokio::test(flavor = "multi_thread")]
async fn context_is_ignored_by_evidence_and_overview() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    ingest(address, envelope(repository, &["check"], COMMIT, &["PASS"])).await;
    let evidence = commit_evidence(address, repository, COMMIT).await;
    let overview_before = overview(address).await;

    for (points, status) in [(&["release"][..], "FAIL"), (&["pre-push"][..], "ERROR")] {
        let mut report = envelope(repository, points, COMMIT, &[status]);
        report["attestation"]["overall"] = json!(status);
        report["attestation"]["context"] = json!("linux-arm64");
        ingest(address, report).await;
    }
    assert_eq!(commit_evidence(address, repository, COMMIT).await, evidence);
    assert_eq!(overview(address).await, overview_before);

    let mut newer = envelope(repository, &["check"], COMMIT, &["FAIL"]);
    newer["attestation"]["overall"] = json!("FAIL");
    newer["attestation"]["context"] = json!("linux-arm64");
    ingest(address, newer).await;
    assert_ne!(commit_evidence(address, repository, COMMIT).await, evidence);
}

// @verifies REQ-0067: both reads resolve only the newest matching link without changing paging or the report.
#[tokio::test]
async fn linked_commits_resolve_by_run_repository_and_sender() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let run_id = "0192f0a0-0000-7000-8000-000000000001";
    let first = commit('1');
    let second = commit('2');
    record_link(address, "github.com/owner/other", "ci", &second, run_id).await;
    record_link(address, repository, "other", &second, run_id).await;

    let mut hook = pre_commit_report(repository);
    hook["attestation"]["run_id"] = json!(run_id);
    let hook_id = ingest(address, hook).await;
    let detail_path = format!("/v1/attestations/{hook_id}");
    let (status, detail) = read_json(address, detail_path.clone()).await;
    assert_eq!(status, 200);
    assert!(detail.get("linked_commit").is_none());
    let (status, page) = read_json(address, "/v1/attestations?limit=1".into()).await;
    assert_eq!(status, 200);
    assert!(page[0].get("linked_commit").is_none());

    record_link(address, repository, "ci", &first, run_id).await;
    record_link(address, repository, "ci", &second, run_id).await;
    let mut reported = envelope(repository, &["pre-push"], COMMIT, &[]);
    reported["attestation"]["run_id"] = json!(run_id);
    let reported_id = ingest(address, reported).await;
    let unrelated = envelope(repository, &["pre-commit"], COMMIT, &[]);
    let unrelated_id = ingest(address, unrelated).await;

    let mut query = format!("/v1/attestations?limit=1&repository={repository}");
    for (id, reported_commit, linked_commit) in [
        (unrelated_id, Some(COMMIT), None),
        (reported_id, Some(COMMIT), Some(second.as_str())),
        (hook_id, None, Some(second.as_str())),
    ] {
        let (status, page) = read_json(address, query.clone()).await;
        assert_eq!(status, 200);
        assert_eq!(page.as_array().unwrap().len(), 1);
        let (status, detail) = read_json(address, format!("/v1/attestations/{id}")).await;
        assert_eq!(status, 200);
        for result in [&page[0], &detail] {
            assert_eq!(result["id"], id);
            assert_eq!(
                result.get("commit"),
                reported_commit.map(Value::from).as_ref()
            );
            assert_eq!(
                result.get("linked_commit"),
                linked_commit.map(Value::from).as_ref()
            );
        }
        query = format!("/v1/attestations?limit=1&repository={repository}&before={id}");
    }
    assert_eq!(read_json(address, query).await, (200, json!([])));
}

// @verifies REQ-0067, REQ-0069: commit detail selects reported and newest linked runs once, with their results.
#[tokio::test]
async fn commit_detail_returns_direct_and_linked_attestations_with_results() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let other_repository = "github.com/owner/other";
    let other_commit = commit('2');
    let run_id = "0192f0a0-0000-7000-8000-000000000001";

    record_link(address, other_repository, "ci", &other_commit, run_id).await;
    record_link(address, repository, "other", &other_commit, run_id).await;
    let mut hook = pre_commit_report(repository);
    hook["attestation"]["run_id"] = json!(run_id);
    let hook_id = ingest(address, hook).await;
    let query =
        |repository, commit| format!("{COMMIT_DETAIL}?repository={repository}&commit={commit}");
    for (repo, commit) in [
        (repository, other_commit.as_str()),
        (other_repository, other_commit.as_str()),
    ] {
        assert_eq!(
            read_json(address, query(repo, commit)).await,
            (200, json!([]))
        );
    }

    record_link(address, repository, "ci", &other_commit, run_id).await;
    record_link(address, repository, "ci", COMMIT, run_id).await;
    let mut both = envelope(repository, &["pre-push"], COMMIT, &[]);
    both["attestation"]["run_id"] = json!(run_id);
    let both_id = ingest(address, both).await;
    let direct_id = ingest(
        address,
        envelope(repository, &["check"], COMMIT, &["WARN", "NOT_RUN"]),
    )
    .await;
    ingest(address, envelope(other_repository, &["check"], COMMIT, &[])).await;

    let (status, page) = read_json(address, query(repository, COMMIT)).await;
    assert_eq!(status, 200);
    let items = page.as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["commit"], COMMIT);
    assert!(items[0].get("linked_commit").is_none());
    assert_eq!(items[1]["commit"], COMMIT);
    assert_eq!(items[1]["linked_commit"], COMMIT);
    assert!(items[2].get("commit").is_none());
    assert_eq!(items[2]["linked_commit"], COMMIT);
    for (item, id) in items.iter().zip([direct_id, both_id, hook_id]) {
        assert_eq!(item["id"], id);
        let (status, mut detail) = read_json(address, format!("/v1/attestations/{id}")).await;
        assert_eq!(status, 200);
        let fields = detail.as_object_mut().unwrap();
        fields.remove("rule_sets");
        fields.remove("ci_run_url");
        assert_eq!(*item, detail);
    }
    let detail_schema = serde_json::from_str::<Value>(include_str!(
        "../why/contracts/read/attestation.schema.json"
    ))
    .unwrap();
    let schema = serde_json::from_str(include_str!(
        "../why/contracts/read/commit-detail.schema.json"
    ))
    .unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "https://ledger.example/attestation.schema.json",
            detail_schema,
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::draft202012::options()
        .with_base_uri("https://ledger.example/commit-detail.schema.json")
        .with_registry(&registry)
        .build(&schema)
        .unwrap()
        .validate(&page)
        .unwrap();
    assert_eq!(
        read_json(address, query(repository, &other_commit)).await,
        (200, json!([]))
    );
    assert_eq!(
        read_json(address, query("github.com/owner/unknown", COMMIT)).await,
        (200, json!([]))
    );
}

// @verifies REQ-0067, REQ-0069, REQ-0118: a pushed run resolves before and after its attestation
// arrives, and a later push moves it from its earlier commit in detail, history and commit detail.
#[tokio::test]
async fn a_run_pushed_again_resolves_to_its_later_commit() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let run_id = "0192f0a0-0000-7000-8000-000000000001";
    let other_run = "0192f0a0-0000-7000-8000-000000000002";
    let rejected = commit('1');
    let rebased = commit('2');
    let parent = commit('3');
    record_push(
        address,
        repository,
        &[(&parent, &[]), (&rejected, &[run_id])],
    )
    .await;

    let mut hook = pre_commit_report(repository);
    hook["attestation"]["run_id"] = json!(run_id);
    let hook_id = ingest(address, hook).await;
    let detail_of =
        |commit: &str| format!("{COMMIT_DETAIL}?repository={repository}&commit={commit}");
    let linked = |page: &Value| -> Vec<(Value, Value)> {
        page.as_array()
            .unwrap()
            .iter()
            .map(|item| (item["id"].clone(), item["linked_commit"].clone()))
            .collect()
    };
    let (status, page) = read_json(address, detail_of(&rejected)).await;
    assert_eq!(status, 200);
    assert_eq!(linked(&page), [(json!(hook_id), json!(rejected))]);

    record_push(address, repository, &[(&rebased, &[run_id, other_run])]).await;
    let mut other = pre_commit_report(repository);
    other["attestation"]["run_id"] = json!(other_run);
    let other_id = ingest(address, other).await;

    assert_eq!(
        read_json(address, detail_of(&rejected)).await,
        (200, json!([]))
    );
    let (status, page) = read_json(address, detail_of(&rebased)).await;
    assert_eq!(status, 200);
    assert_eq!(
        linked(&page),
        [
            (json!(other_id), json!(rebased)),
            (json!(hook_id), json!(rebased))
        ]
    );
    let (status, detail) = read_json(address, format!("/v1/attestations/{hook_id}")).await;
    assert_eq!(status, 200);
    assert_eq!(detail["linked_commit"], json!(rebased));
    let (status, history) =
        read_json(address, format!("/v1/attestations?repository={repository}")).await;
    assert_eq!(status, 200);
    assert_eq!(
        linked(&history),
        [
            (json!(other_id), json!(rebased)),
            (json!(hook_id), json!(rebased))
        ]
    );
}

fn hook_run(repository: &str, point: &str, overall: &str, run_id: &str) -> Value {
    let mut report = envelope(repository, &[point], COMMIT, &[]);
    let attestation = report["attestation"].as_object_mut().unwrap();
    attestation.remove("commit");
    attestation.insert("overall".into(), json!(overall));
    attestation.insert("run_id".into(), json!(run_id));
    report
}

fn validate_commit_pushes(page: &Value) {
    let detail_schema = serde_json::from_str::<Value>(include_str!(
        "../why/contracts/read/attestation.schema.json"
    ))
    .unwrap();
    let schema = serde_json::from_str(include_str!(
        "../why/contracts/read/commit-pushes.schema.json"
    ))
    .unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "https://ledger.example/attestation.schema.json",
            detail_schema,
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::draft202012::options()
        .with_base_uri("https://ledger.example/commit-pushes.schema.json")
        .with_registry(&registry)
        .build(&schema)
        .unwrap()
        .validate(page)
        .unwrap();
}

// @verifies REQ-0119: the newest push records of a commit carry the pre-push run, the check at
// each new object ID and the runs per commit, and a later push takes a relinked run away from the
// earlier record.
#[tokio::test]
async fn commit_pushes_return_the_records_that_contain_a_commit() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let run = |number: u8| format!("0192f0a0-0000-7000-8000-0000000000{number:02x}");
    let (parent, pushed, later) = (commit('1'), commit('2'), commit('3'));
    let query = |commit: &str| format!("{COMMIT_PUSHES}?repository={repository}&commit={commit}");

    post_push(
        address,
        json!({
            "repository": repository, "sender": "ci", "run_id": run(9), "truncated": true,
            "ref_updates": [{"ref": "refs/heads/main", "old": null, "new": pushed}],
            "commits": [
                {"commit": parent, "run_ids": [run(1)]},
                {"commit": pushed, "run_ids": [run(2), run(3), run(4)]}
            ]
        }),
    )
    .await;
    ingest(address, hook_run(repository, "pre-commit", "FAIL", &run(1))).await;
    ingest(address, hook_run(repository, "pre-commit", "PASS", &run(2))).await;
    ingest(
        address,
        hook_run(repository, "commit-msg", "ERROR", &run(3)),
    )
    .await;
    ingest(address, hook_run(repository, "pre-commit", "PASS", &run(4))).await;
    ingest(
        address,
        hook_run("github.com/owner/other", "pre-commit", "PASS", &run(2)),
    )
    .await;

    let (status, page) = read_json(address, query(&pushed)).await;
    assert_eq!(status, 200);
    validate_commit_pushes(&page);
    let [record] = &page.as_array().unwrap()[..] else {
        panic!("one record: {page}");
    };
    assert_eq!(record["sender"], "ci");
    assert_eq!(record["truncated"], true);
    assert_eq!(record["pre_push"], Value::Null);
    assert_eq!(
        record["ref_updates"],
        json!([{"ref": "refs/heads/main", "old": null, "new": pushed, "check": null}])
    );
    assert_eq!(
        record["commits"],
        json!([
            {"commit": parent, "runs": [
                {"execution_point": "pre-commit", "count": 1, "not_passed": 1}
            ]},
            {"commit": pushed, "runs": [
                {"execution_point": "commit-msg", "count": 1, "not_passed": 1},
                {"execution_point": "pre-commit", "count": 2, "not_passed": 0}
            ]}
        ])
    );
    assert_eq!(read_json(address, query(&parent)).await.1, page);

    let mut pre_push = envelope(repository, &["pre-push"], &pushed, &[]);
    pre_push["attestation"]["run_id"] = json!(run(9));
    let pre_push_id = ingest(address, pre_push).await;
    let check_id = ingest(address, envelope(repository, &["check"], &pushed, &[])).await;
    let (_, page) = read_json(address, query(&pushed)).await;
    assert_eq!(
        page[0]["pre_push"],
        json!({"id": pre_push_id, "execution_points": ["pre-push"], "overall": "PASS"})
    );
    assert_eq!(
        page[0]["ref_updates"][0]["check"],
        json!({"id": check_id, "overall": "PASS"})
    );

    record_push(address, repository, &[(&pushed, &[]), (&later, &[&run(3)])]).await;
    let (status, page) = read_json(address, query(&pushed)).await;
    assert_eq!(status, 200);
    validate_commit_pushes(&page);
    let records = page.as_array().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["truncated"], false);
    assert_eq!(records[0]["pre_push"], Value::Null);
    assert_eq!(
        records[0]["ref_updates"],
        json!([{"ref": "refs/heads/main", "old": null, "new": later, "check": null}])
    );
    assert_eq!(
        records[0]["commits"],
        json!([
            {"commit": pushed, "runs": []},
            {"commit": later, "runs": [
                {"execution_point": "commit-msg", "count": 1, "not_passed": 1}
            ]}
        ])
    );
    assert_eq!(
        records[1]["commits"][1]["runs"],
        json!([{"execution_point": "pre-commit", "count": 2, "not_passed": 0}])
    );
    assert_eq!(
        read_json(address, query(&later)).await.1,
        json!([records[0]])
    );

    for _ in 0..2 {
        record_push(address, repository, &[(&pushed, &[])]).await;
    }
    let (_, page) = read_json(address, query(&pushed)).await;
    assert_eq!(page.as_array().unwrap().len(), 3);
    assert_eq!(page[2], records[0]);
    for (repo, commit) in [
        (repository, commit('4')),
        ("github.com/owner/other", pushed.clone()),
    ] {
        assert_eq!(
            read_json(
                address,
                format!("{COMMIT_PUSHES}?repository={repo}&commit={commit}")
            )
            .await,
            (200, json!([]))
        );
    }
}

// @verifies REQ-0119: a record stored before the ledger kept the truncation flag returns null.
#[tokio::test]
async fn commit_pushes_return_an_unknown_truncation_as_null() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let repository = "github.com/owner/project";
    let push_id: i64 = sqlx::query_scalar(
        "insert into pushes (repository, sender, repository_id)
         values ($1, 'ci', identify_repository($1)) returning id",
    )
    .bind(repository)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into push_ref_updates (push_id, position, ref_name, old_sha, new_sha)
         values ($1, 0, 'refs/heads/main', null, $2)",
    )
    .bind(push_id)
    .bind(COMMIT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into push_commits (push_id, repository, position, commit_sha, repository_id)
         values ($1, $2, 0, $3, identify_repository($2))",
    )
    .bind(push_id)
    .bind(repository)
    .bind(COMMIT)
    .execute(&pool)
    .await
    .unwrap();
    ingest(address, envelope(repository, &["check"], &commit('9'), &[])).await;
    let (status, page) = read_json(
        address,
        format!("{COMMIT_PUSHES}?repository={repository}&commit={COMMIT}"),
    )
    .await;
    assert_eq!(status, 200);
    validate_commit_pushes(&page);
    assert_eq!(page.as_array().map(Vec::len), Some(1));
    assert_eq!(page[0]["truncated"], Value::Null);
    assert_eq!(page[0]["commits"], json!([{"commit": COMMIT, "runs": []}]));
}

// @verifies REQ-0069: the bound applies after matching and retains the newest rows in order.
#[tokio::test]
async fn commit_detail_limits_results_to_the_newest_100_matches() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let mut expected = Vec::new();
    for _ in 0..101 {
        expected.push(ingest(address, envelope(repository, &["check"], COMMIT, &[])).await);
    }
    ingest(address, envelope(repository, &["check"], &commit('2'), &[])).await;
    let (status, page) = read_json(
        address,
        format!("{COMMIT_DETAIL}?repository={repository}&commit={COMMIT}"),
    )
    .await;
    assert_eq!(status, 200);
    let ids: Vec<_> = page
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        expected[1..]
            .iter()
            .rev()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
}

// @verifies REQ-0069, REQ-0119: missing, malformed, repeated and unknown parameters return 400.
#[tokio::test]
async fn commit_detail_rejects_invalid_parameters() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    for query in [
        "repository=repo".to_owned(),
        format!("commit={COMMIT}"),
        format!("repository=&commit={COMMIT}"),
        format!("repository=repo%00&commit={COMMIT}"),
        "repository=repo&commit=abc".to_owned(),
        format!("repository=repo&commit={}", "g".repeat(40)),
        format!("repository=repo&repository=other&commit={COMMIT}"),
        format!("repository=repo&commit={COMMIT}&commit={COMMIT}"),
        format!("repository=repo&commit={COMMIT}&limit=1"),
    ] {
        for path in [COMMIT_DETAIL, COMMIT_PUSHES] {
            assert_eq!(
                read_json(address, format!("{path}?{query}")).await.0,
                400,
                "{path}?{query}"
            );
        }
    }
}

// @verifies REQ-0022, REQ-0049: every malformed or out-of-range parameter is 400.
#[tokio::test(flavor = "multi_thread")]
async fn history_rejects_invalid_paging_parameters() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;

    for query in [
        "?limit=0",
        "?limit=201",
        "?limit=-1",
        "?limit=abc",
        "?limit=",
        "?limit=1.5",
        "?limit=99999999999999999999",
        "?limit=1&limit=2",
        "?before=not-a-uuid",
        "?before=",
        "?before=0190a8c2-0000-7000-8000-00000000000g",
        "?repository",
        "?repository=",
        "?repository=github.com/owner/project&repository=github.com/owner/project",
        "?repository=github.com%2Fowner%2Fproject%00",
        "?offset=1",
    ] {
        let path = format!("/v1/attestations{query}");
        let (status, _) = tokio::task::spawn_blocking(move || get(address, &path))
            .await
            .expect("the request finishes");
        assert_eq!(status, 400, "{query}");
    }
}

const OVERVIEW: &str = "/v1/repositories/overview";
const SET_MONITORING: &str = "/v1/repositories/monitoring";
const CLEAR_MONITORING: &str = "/v1/repositories/monitoring/clear";

async fn write_monitoring(address: SocketAddr, path: &'static str, request: Value) -> u16 {
    tokio::task::spawn_blocking(move || post(address, path, &request.to_string()).0)
        .await
        .unwrap()
}

async fn grant_administrator(pool: &PgPool, repository: &str, user: i64) {
    sqlx::query(
        "insert into repository_access_users
             (repository_id, user_id, permission, administrator)
         select repository_id, $2, 'admin', true
         from repository_names where name = $1",
    )
    .bind(repository)
    .bind(user)
    .execute(pool)
    .await
    .expect("grant administrator access");
}

fn monitoring_actor(repository: &str) -> Value {
    json!({
        "sender": "cockpit", "repository": repository,
        "actor": "123", "actor_name": "A. Viewer"
    })
}

fn assert_full_monitoring(entry: &Value) {
    assert_eq!(entry["monitoring"], "full");
    for field in [
        "monitoring_note",
        "monitoring_set_by",
        "monitoring_set_by_name",
        "monitoring_set_at",
    ] {
        assert_eq!(entry[field], Value::Null, "{field}");
    }
}

async fn overview(address: SocketAddr) -> Value {
    overview_at(address, OVERVIEW).await
}

async fn overview_at(address: SocketAddr, path: &'static str) -> Value {
    let (status, body) = read(address, path).await;
    assert_eq!(status, 200, "{body}");
    let response: Value = serde_json::from_str(&body).expect("overview JSON");
    let validator = read_validator("repository-overview");
    assert!(validator.is_valid(&response), "{response}");
    response
}

fn overview_entry<'a>(response: &'a Value, repository: &str) -> &'a Value {
    response["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["repository"] == repository)
        .unwrap_or_else(|| panic!("missing {repository} from {response}"))
}

async fn sync_at(
    address: SocketAddr,
    scope: &str,
    completed_at: chrono::DateTime<chrono::Utc>,
    inventory: &[(&str, bool)],
    heads: &[Value],
) {
    let read_at = completed_at.min(sync_now());
    let inventory: Vec<_> = inventory
        .iter()
        .map(|(name, archived)| {
            let access = access("all", read_at, &[user(1, "pull", false)]);
            inventory_entry(name, *archived, &access)
        })
        .collect();
    post_sync(address, scope, completed_at, &inventory, heads).await;
}

fn observed(name: &str, commit: &str, at: chrono::DateTime<chrono::Utc>) -> Value {
    json!({
        "name": name, "branch": "main", "commit_sha": commit,
        "committed_at": at, "observed_at": at
    })
}

fn assert_state(entry: &Value, state: &str, token: &str) {
    assert_eq!(entry["state"], state, "{entry}");
    assert_eq!(entry["status_token"], token, "{entry}");
}

async fn database_now(pool: &PgPool) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar("select date_trunc('second', statement_timestamp())")
        .fetch_one(pool)
        .await
        .unwrap()
}

// @verifies REQ-0015: latest summaries require a commit.
// @verifies REQ-0040, REQ-0041, REQ-0046, REQ-0048, REQ-0059, REQ-0060: hook reports without a commit
// leave evidence, release links, Rule Set completeness and repository status unchanged.
// @verifies REQ-0067: those reads work even with the link table unavailable.
#[tokio::test]
async fn attestations_without_a_commit_leave_latest_and_evidence_reads_unchanged() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let repository = "github.com/owner/project";
    let recorded = database_now(&pool).await;
    sync_at(
        address,
        "owner/*",
        recorded,
        &[("project", false)],
        &[observed("project", COMMIT, recorded)],
    )
    .await;
    let rules = register_compliance_rules(address, &pool).await;
    let baseline = set_binding("baseline", "1.0", &["check"]);
    ingest(
        address,
        compliance_evidence(repository, &["check"], &[baseline], &rules, &["PASS"; 5]),
    )
    .await;
    ingest(address, envelope(repository, &["pre-push"], COMMIT, &[])).await;
    record_release(address, repository, "v1", COMMIT).await;
    let before_overview = overview(address).await;
    assert_state(
        overview_entry(&before_overview, repository),
        "current",
        "status-passed",
    );
    let paths = [
        "/v1/attestations/latest".to_owned(),
        format!("{COMMIT_EVIDENCE}?repository={repository}&commit={COMMIT}"),
        format!("/v1/releases?repository={repository}"),
        "/v1/releases/latest".to_owned(),
        format!("/v1/releases/detail?repository={repository}&version=v1"),
        SET_COMPLIANCE.to_owned(),
        COMPLETED_SETS.to_owned(),
    ];
    let mut before = Vec::new();
    for path in &paths {
        let response = read_json(address, path.clone()).await;
        assert_eq!(response.0, 200, "{path}");
        before.push(response);
    }

    let mut hook = compliance_evidence(
        repository,
        &["pre-push"],
        &[set_binding("baseline", "9.0", &["pre-push"])],
        &rules,
        &["FAIL"; 5],
    );
    hook["attestation"]
        .as_object_mut()
        .unwrap()
        .remove("commit");
    hook["attestation"]["overall"] = json!("FAIL");
    hook["attestation"]["agent"] = json!("local agent");
    let run_id = "0192f0a0-0000-7000-8000-000000000001";
    hook["attestation"]["run_id"] = json!(run_id);
    ingest(address, hook.clone()).await;
    hook["attestation"]["repository"] = json!("github.com/owner/hook-only");
    ingest(address, hook).await;
    for repository in [repository, "github.com/owner/hook-only"] {
        record_link(address, repository, "ci", COMMIT, run_id).await;
    }

    assert_eq!(overview(address).await, before_overview);
    for (path, expected) in paths.iter().zip(&before) {
        assert_eq!(&read_json(address, path.clone()).await, expected, "{path}");
    }

    sqlx::query("alter table commit_links rename to unavailable_commit_links")
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(overview(address).await, before_overview);
    for (path, expected) in paths.into_iter().zip(before) {
        assert_eq!(read_json(address, path.clone()).await, expected, "{path}");
    }
    assert_eq!(
        commit_evidence(address, "github.com/owner/hook-only", COMMIT).await,
        Value::Null
    );
}

// @verifies REQ-0059, REQ-0060: one read includes only applicable repositories and scopes,
// and selects the newest reports independently of the state of observed-head evidence.
#[tokio::test]
async fn repository_overview_selects_reports_and_uses_covering_heartbeats() {
    use chrono::TimeDelta;

    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    assert_eq!(
        overview(address).await,
        json!({"heartbeat": {"completed_at": null, "stale": true}, "repositories": []})
    );

    let now = database_now(&pool).await;
    let stale = now - TimeDelta::hours(2);
    let archived_sync = now - TimeDelta::hours(3);
    let owner_wide = now - TimeDelta::minutes(15);
    let specific = now - TimeDelta::minutes(5);
    let current = "github.com/owner/current";
    let unobserved = "github.com/owner/unobserved";
    let archived = "github.com/archive/archived";
    let no_check = "github.com/owner/no-check";
    let unmanaged = "github.com/owner/unmanaged";
    let stale_repository = "github.com/stale/empty";
    let head = observed("current", COMMIT, owner_wide);
    let mut check = envelope(current, &["check", "ci"], COMMIT, &["FAIL"]);
    check["attestation"]["overall"] = json!("FAIL");
    let before = ingest(address, check).await;
    let archived_check = ingest(address, envelope(archived, &["check"], COMMIT, &[])).await;
    ingest(address, envelope(unobserved, &["check"], COMMIT, &[])).await;
    ingest(address, envelope(no_check, &["ci"], COMMIT, &[])).await;
    ingest(address, envelope(unmanaged, &["check"], COMMIT, &[])).await;

    sync_at(address, "stale/*", stale, &[("empty", false)], &[]).await;
    assert_state(
        overview_entry(&overview(address).await, stale_repository),
        "unknown",
        "status-not-run",
    );
    sync_at(
        address,
        "owner/*",
        owner_wide,
        &[
            ("current", false),
            ("unobserved", false),
            ("no-check", false),
            ("never", false),
        ],
        &[head],
    )
    .await;
    sync_at(
        address,
        "owner/current",
        specific,
        &[("current", false)],
        &[],
    )
    .await;
    sync_at(
        address,
        "archive/archived",
        archived_sync,
        &[("archived", true)],
        &[],
    )
    .await;
    sync_at(address, "unrelated/*", now, &[], &[]).await;

    record_release(address, current, "z", COMMIT).await;
    record_release(address, current, "a", &commit('2')).await;
    register_target(address, "deployer", "staging").await;
    register_target(address, "infra", "production").await;
    for (sender, target, repository) in [
        ("deployer", "staging", current),
        ("infra", "production", current),
        ("deployer", "staging", "github.com/owner/fact-only"),
    ] {
        record_deployment(
            address,
            json!({
                "sender": sender, "auth_method": "api_key", "target": target,
                "repository": repository, "commit": COMMIT
            }),
        )
        .await;
    }
    sqlx::query("update release_facts set received_at = $1")
        .bind(owner_wide)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update deployment_events set received_at = $1")
        .bind(specific)
        .execute(&pool)
        .await
        .unwrap();
    rebuild_current_state(&pool)
        .await
        .expect("rebuild the current state");

    let response = overview(address).await;
    assert_eq!(
        response["heartbeat"],
        json!({"completed_at": stale, "stale": true})
    );
    let names: Vec<_> = response["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["repository"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            current,
            "github.com/owner/never",
            no_check,
            unobserved,
            stale_repository
        ]
    );
    for entry in response["repositories"].as_array().unwrap() {
        assert_eq!(entry["archived"], false);
    }

    let with_archived =
        overview_at(address, "/v1/repositories/overview?include_archived=true").await;
    assert_eq!(with_archived["heartbeat"], response["heartbeat"]);
    let mut entries = with_archived["repositories"].as_array().unwrap().clone();
    let archived_entry = entries.remove(0);
    assert_eq!(archived_entry["repository"], archived);
    assert_eq!(archived_entry["platform"], "github");
    assert_eq!(archived_entry["managed"], true);
    assert_eq!(archived_entry["archived"], true);
    assert_eq!(archived_entry["latest_check"]["id"], archived_check);
    assert_eq!(
        archived_entry["heartbeat_completed_at"],
        json!(archived_sync)
    );
    assert_eq!(entries, *response["repositories"].as_array().unwrap());
    assert_eq!(
        overview_at(address, "/v1/repositories/overview?include_archived=false").await,
        response
    );
    assert_eq!(
        read(address, "/v1/repositories/overview?include_archived=yes")
            .await
            .0,
        400
    );

    let entry = overview_entry(&response, current);
    assert_state(entry, "current", "status-passed");
    assert_eq!(entry["heartbeat_completed_at"], json!(specific));
    assert_eq!(entry["head"]["direct_evidence"], true);
    assert_eq!(entry["latest_check"]["id"], before);
    assert_eq!(entry["latest_check"]["overall"], "FAIL");
    assert_eq!(
        entry["latest_check"]["failed_rules"]["total"], 1,
        "the results of the check are named"
    );
    assert_eq!(
        archived_entry["latest_check"]["failed_rules"],
        json!({"total": 0, "entries": []})
    );
    assert_eq!(entry["observed_heads_since_evidence"], 0);
    assert_eq!(
        entry["last_evidence_at"],
        entry["latest_check"]["received_at"]
    );
    assert_eq!(
        entry["latest_release"],
        json!({"version": "z", "commit": COMMIT, "received_at": owner_wide})
    );
    assert_eq!(
        entry["latest_deployment"],
        json!({"owner": "infra", "name": "production", "received_at": specific})
    );

    let entry = overview_entry(&response, no_check);
    assert_state(entry, "never_integrated", "status-failed");
    assert_eq!(entry["heartbeat_completed_at"], json!(owner_wide));
    for field in [
        "head",
        "latest_check",
        "last_evidence_at",
        "latest_release",
        "latest_deployment",
    ] {
        assert_eq!(entry[field], Value::Null, "{field}");
    }
    assert_state(
        overview_entry(&response, "github.com/owner/never"),
        "never_integrated",
        "status-failed",
    );
    assert_state(
        overview_entry(&response, unobserved),
        "unknown",
        "status-not-run",
    );
    assert!(!names.contains(&unmanaged), "{response}");
    let entry = overview_entry(&response, stale_repository);
    assert_state(entry, "unknown", "status-not-run");
    assert_eq!(entry["heartbeat_completed_at"], json!(stale));

    let stored: (bool, i64) = sqlx::query_as(
        "select archived, (select count(*) from attestations a where a.repository_id = i.repository_id)
         from repository_inventory i join repository_names n using (repository_id)
         where n.name = $1",
    )
    .bind(archived)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (true, 1));
}

// @verifies REQ-0060: pending starts at the first uncovered observation, overdue advances
// with elapsed time, and a late check changes evidence for its exact observed head.
#[tokio::test]
async fn repository_overview_derives_pending_and_overdue_from_observation_time() {
    use chrono::TimeDelta;

    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let now = database_now(&pool).await;
    let first = now - TimeDelta::days(4);
    let covered = now - TimeDelta::minutes(30);
    let pending = now - TimeDelta::minutes(10);
    let one = commit('1');
    let two = commit('2');
    let three = commit('3');
    let repositories = [("late", false), ("old", false)];
    let late = "github.com/owner/late";
    let old = "github.com/owner/old";
    ingest(address, envelope(old, &["check"], COMMIT, &[])).await;
    sync_at(
        address,
        "owner/*",
        first,
        &repositories,
        &[observed("old", &one, first), observed("late", &one, first)],
    )
    .await;
    sync_at(
        address,
        "owner/*",
        covered,
        &repositories,
        &[observed("late", &two, covered)],
    )
    .await;
    sync_at(
        address,
        "owner/*",
        pending,
        &repositories,
        &[observed("late", &three, pending)],
    )
    .await;

    // Late evidence on an older observed head moves the start of the gap forward.
    let covered_check = ingest(address, envelope(late, &["check"], &two, &[])).await;
    ingest(address, envelope(late, &["pre-push"], &three, &[])).await;
    ingest(address, pre_commit_report(late)).await;
    let response = overview(address).await;
    assert_eq!(
        response["heartbeat"],
        json!({"completed_at": pending, "stale": false})
    );
    let entry = overview_entry(&response, late);
    assert_state(entry, "pending", "status-allowed");
    assert_eq!(entry["latest_check"]["id"], covered_check);
    assert_eq!(entry["pending_since"], json!(pending));
    assert_eq!(entry["head"]["direct_evidence"], false);
    assert_eq!(entry["observed_heads_since_evidence"], 1);
    assert_eq!(entry["overdue_steps"], Value::Null);
    assert!(entry["pending_age_seconds"].as_i64().unwrap() >= 600);
    let entry = overview_entry(&response, old);
    assert_state(entry, "overdue", "status-warning");
    assert_eq!(entry["pending_since"], json!(first));
    assert_eq!(entry["observed_heads_since_evidence"], 1);
    assert_eq!(entry["overdue_step"], 3);
    assert_eq!(entry["overdue_steps"], 4);

    let exact = ingest(address, envelope(late, &["check"], &three, &[])).await;
    let newest = ingest(address, envelope(late, &["check"], COMMIT, &[])).await;
    let response = overview(address).await;
    let entry = overview_entry(&response, late);
    assert_state(entry, "current", "status-passed");
    assert_eq!(entry["head"]["direct_evidence"], true);
    assert_eq!(entry["observed_heads_since_evidence"], 0);
    assert_eq!(entry["pending_since"], Value::Null);
    assert_ne!(exact, newest);
    assert_eq!(entry["latest_check"]["id"], newest);
    assert_eq!(entry["latest_check"]["commit"], COMMIT);
}

// @verifies REQ-0071, REQ-0072: settings round-trip without changing derived status.
#[tokio::test]
async fn repository_monitoring_round_trips_through_the_overview() {
    use chrono::TimeDelta;

    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let now = database_now(&pool).await;
    let repository = "github.com/owner/profile";
    sync_at(address, "owner/*", now, &[("profile", false)], &[]).await;
    grant_administrator(&pool, repository, 123).await;
    grant_administrator(&pool, repository, 456).await;

    let response = overview(address).await;
    let entry = overview_entry(&response, repository);
    assert_full_monitoring(entry);
    assert_state(entry, "never_integrated", "status-failed");

    let actor = monitoring_actor(repository);
    let mut setting = actor.clone();
    setting["mode"] = json!("lenient");
    setting["note"] = json!("Checks run in another repository");
    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting.clone()).await,
        204
    );
    let response = overview(address).await;
    let entry = overview_entry(&response, repository);
    assert_eq!(entry["monitoring"], "lenient");
    assert_eq!(entry["monitoring_note"], setting["note"]);
    assert_eq!(entry["monitoring_set_by"], actor["actor"]);
    assert_eq!(entry["monitoring_set_by_name"], actor["actor_name"]);
    let set_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(entry["monitoring_set_at"].clone()).unwrap();
    assert!(set_at >= now && set_at < database_now(&pool).await + TimeDelta::seconds(1));
    assert_state(entry, "never_integrated", "status-failed");

    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting.clone()).await,
        204
    );
    let repeated = overview(address).await;
    assert_eq!(overview_entry(&repeated, repository), entry);

    setting["mode"] = json!("ignored");
    setting["note"] = json!("Profile README only");
    setting["actor"] = json!("456");
    setting["actor_name"] = json!("B. Viewer");
    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting.clone()).await,
        204
    );
    let response = overview(address).await;
    let entry = overview_entry(&response, repository);
    assert_eq!(entry["monitoring"], "ignored");
    assert_eq!(entry["monitoring_note"], setting["note"]);
    assert_eq!(entry["monitoring_set_by"], setting["actor"]);
    assert_eq!(entry["monitoring_set_by_name"], setting["actor_name"]);
    let changed_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(entry["monitoring_set_at"].clone()).unwrap();
    assert!(changed_at > set_at && changed_at < database_now(&pool).await + TimeDelta::seconds(1));
    assert_state(entry, "never_integrated", "status-failed");

    for _ in 0..2 {
        assert_eq!(
            write_monitoring(address, CLEAR_MONITORING, actor.clone()).await,
            204
        );
        let response = overview(address).await;
        let entry = overview_entry(&response, repository);
        assert_full_monitoring(entry);
        assert_state(entry, "never_integrated", "status-failed");
    }
}

// @verifies REQ-0193: each present entry states its conditions from its own fields, and an
// archived one has none.
#[tokio::test]
async fn the_overview_states_the_conditions_of_present_repositories() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let now = database_now(&pool).await;
    let mut check = envelope("github.com/owner/failing", &["check"], COMMIT, &["FAIL"]);
    check["attestation"]["overall"] = json!("FAIL");
    ingest(address, check).await;
    ingest(
        address,
        envelope("github.com/owner/unobserved", &["check"], COMMIT, &[]),
    )
    .await;
    sync_at(
        address,
        "owner/*",
        now,
        &[("failing", false), ("unobserved", false), ("old", true)],
        &[],
    )
    .await;

    let response = overview_at(address, "/v1/repositories/overview?include_archived=true").await;
    let failing = overview_entry(&response, "github.com/owner/failing");
    assert!(failing["since"].is_string(), "{failing}");
    let expected = json!({"state": "to_fix", "reason": "ci_failed", "since": failing["since"]});
    assert_eq!(failing["conditions"]["full"], expected);
    assert_eq!(failing["conditions"]["lenient"], expected);
    assert_eq!(failing["conditions"]["ignored"]["reason"], "ignored");
    let unobserved = overview_entry(&response, "github.com/owner/unobserved");
    assert_eq!(unobserved["conditions"]["full"]["reason"], "no_commit");
    let archived = overview_entry(&response, "github.com/owner/old");
    assert!(archived.get("conditions").is_none(), "{archived}");
}

const MONITORING_HISTORY: &str = "/v1/repositories/monitoring-history";

async fn monitoring_history(address: SocketAddr, query: &str) -> Vec<Value> {
    let (status, body) = read_json(address, format!("{MONITORING_HISTORY}?{query}")).await;
    assert_eq!(status, 200, "{body}");
    let schema = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    let registry = jsonschema::Registry::new()
        .add(
            "https://ledger.example/read/attestation.schema.json",
            schema(include_str!(
                "../why/contracts/read/attestation.schema.json"
            )),
        )
        .unwrap()
        .add(
            "https://ledger.example/ingest/repository-monitoring.schema.json",
            schema(include_str!(
                "../why/contracts/ingest/repository-monitoring.schema.json"
            )),
        )
        .unwrap()
        .prepare()
        .unwrap();
    let validator = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .with_base_uri("https://ledger.example/read/monitoring-history.schema.json")
        .with_registry(&registry)
        .build(&schema(include_str!(
            "../why/contracts/read/monitoring-history.schema.json"
        )))
        .unwrap();
    assert!(validator.is_valid(&body), "{body}");
    body.as_array().expect("an array").clone()
}

// @verifies REQ-0071, REQ-0120: every change and clear is kept as an event, a write that changes nothing is not.
#[tokio::test]
async fn monitoring_changes_are_appended_as_events() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let repository = "github.com/owner/profile";
    sync_at(
        address,
        "owner/*",
        database_now(&pool).await,
        &[("profile", false)],
        &[],
    )
    .await;
    grant_administrator(&pool, repository, 123).await;
    grant_administrator(&pool, repository, 456).await;
    let query = format!("repository={repository}");
    assert_eq!(
        monitoring_history(address, &query).await,
        Vec::<Value>::new()
    );

    let actor = monitoring_actor(repository);
    let mut lenient = actor.clone();
    lenient["mode"] = json!("lenient");
    lenient["note"] = json!("Checks run in another repository");
    let mut ignored = actor.clone();
    ignored["mode"] = json!("ignored");
    ignored["note"] = json!("Profile README only");
    ignored["actor"] = json!("456");
    ignored["actor_name"] = json!("B. Viewer");
    let writes = [
        (SET_MONITORING, &lenient, 1),
        (SET_MONITORING, &lenient, 1),
        (SET_MONITORING, &ignored, 2),
        (CLEAR_MONITORING, &actor, 3),
        (CLEAR_MONITORING, &actor, 3),
    ];
    for (path, request, events) in writes {
        assert_eq!(write_monitoring(address, path, request.clone()).await, 204);
        assert_eq!(monitoring_history(address, &query).await.len(), events);
    }

    let history = monitoring_history(address, &query).await;
    let fields = |event: &Value| {
        ["event", "mode", "note", "actor", "actor_name"].map(|field| event[field].clone())
    };
    assert_eq!(
        fields(&history[0]),
        [
            json!("clear"),
            Value::Null,
            Value::Null,
            json!("123"),
            json!("A. Viewer")
        ]
    );
    assert_eq!(
        fields(&history[1]),
        [
            json!("set"),
            json!("ignored"),
            ignored["note"].clone(),
            json!("456"),
            json!("B. Viewer")
        ]
    );
    assert_eq!(
        fields(&history[2]),
        [
            json!("set"),
            json!("lenient"),
            lenient["note"].clone(),
            json!("123"),
            json!("A. Viewer")
        ]
    );
    let times: Vec<chrono::DateTime<chrono::Utc>> = history
        .iter()
        .map(|event| serde_json::from_value(event["occurred_at"].clone()).unwrap())
        .collect();
    assert!(times[0] >= times[1] && times[1] >= times[2]);
    let (_, current): (u16, Value) = read_json(address, OVERVIEW.to_string()).await;
    assert_full_monitoring(overview_entry(&current, repository));
}

// @verifies REQ-0120, REQ-0117: the history pages newest first with a cursor, names the repository in any case and rejects invalid parameters.
#[tokio::test]
async fn monitoring_history_pages_newest_first() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let repository = "github.com/owner/profile";
    let other = "github.com/owner/other";
    sync_at(
        address,
        "owner/*",
        database_now(&pool).await,
        &[("profile", false), ("other", false)],
        &[],
    )
    .await;
    for name in [repository, other] {
        grant_administrator(&pool, name, 123).await;
    }
    for (name, note) in [
        (repository, "one"),
        (repository, "two"),
        (repository, "three"),
        (other, "elsewhere"),
    ] {
        let mut request = monitoring_actor(name);
        request["mode"] = json!("lenient");
        request["note"] = json!(note);
        assert_eq!(
            write_monitoring(address, SET_MONITORING, request).await,
            204
        );
    }
    let notes = |events: &[Value]| -> Vec<Value> {
        events.iter().map(|event| event["note"].clone()).collect()
    };

    let all = monitoring_history(address, "repository=GitHub.com/Owner/Profile").await;
    assert_eq!(notes(&all), [json!("three"), json!("two"), json!("one")]);
    let first = monitoring_history(address, &format!("repository={repository}&limit=2")).await;
    assert_eq!(notes(&first), [json!("three"), json!("two")]);
    let cursor = first[1]["id"].as_str().unwrap();
    let second = monitoring_history(
        address,
        &format!("repository={repository}&limit=2&before={cursor}"),
    )
    .await;
    assert_eq!(notes(&second), [json!("one")]);
    let past = second[0]["id"].as_str().unwrap();
    assert_eq!(
        monitoring_history(address, &format!("repository={repository}&before={past}")).await,
        Vec::<Value>::new()
    );

    let other_cursor = monitoring_history(address, &format!("repository={other}")).await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for query in [
        String::new(),
        "repository=".into(),
        format!("repository={repository}%00"),
        format!("repository={repository}&repository={repository}"),
        format!("repository={repository}&limit=0"),
        format!("repository={repository}&limit=201"),
        format!("repository={repository}&before=0"),
        format!("repository={repository}&before=x"),
        format!("repository={repository}&before=999999999"),
        format!("repository={repository}&before={other_cursor}"),
        format!("repository={repository}&offset=1"),
    ] {
        let (status, _) = read_json(address, format!("{MONITORING_HISTORY}?{query}")).await;
        assert_eq!(status, 400, "{query}");
    }
    assert_eq!(
        monitoring_history(address, "repository=github.com/owner/unknown").await,
        Vec::<Value>::new()
    );
}

// @verifies REQ-0071, REQ-0072, REQ-0117: only known repositories, named in any case, and valid writes are accepted.
#[tokio::test]
async fn repository_monitoring_validates_the_request_and_the_repository_key() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let repository = "github.com/owner/unmanaged";
    let actor = monitoring_actor(repository);
    let mut setting = actor.clone();
    setting["mode"] = json!("ignored");
    setting["note"] = json!("An exception");
    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting.clone()).await,
        404
    );
    assert_eq!(
        write_monitoring(address, CLEAR_MONITORING, actor.clone()).await,
        404
    );
    for (length, status) in [(2048, 404), (2049, 400)] {
        let key = format!("host/owner/{}", "r".repeat(length - "host/owner/".len()));
        assert_eq!(
            write_monitoring(address, CLEAR_MONITORING, monitoring_actor(&key)).await,
            status
        );
    }

    // An attestation establishes a known key even before it carries a commit,
    // but without stored access nobody administers it.
    ingest(address, pre_commit_report(repository)).await;
    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting.clone()).await,
        403
    );
    ingest(address, envelope(repository, &["check"], COMMIT, &[])).await;
    sync_at(
        address,
        "owner/*",
        database_now(&pool).await,
        &[("unmanaged", false)],
        &[],
    )
    .await;
    grant_administrator(&pool, repository, 123).await;
    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting.clone()).await,
        204
    );
    let response = overview(address).await;
    let entry = overview_entry(&response, repository);
    assert_eq!(entry["monitoring"], "ignored");

    assert_eq!(write_monitoring(address, SET_MONITORING, actor).await, 400);
    assert_eq!(
        write_monitoring(address, CLEAR_MONITORING, setting.clone()).await,
        400
    );
    for (field, invalid) in [
        ("mode", json!("full")),
        ("mode", json!("unknown")),
        ("note", json!(" \t\n")),
        ("note", json!("x".repeat(1001))),
        ("note", json!("contains\u{0}null")),
        ("actor", json!("")),
        ("actor", json!("github:123")),
        ("actor", json!("0123")),
        ("actor", json!("9223372036854775808")),
        ("sender", json!("github-collector")),
    ] {
        let mut request = setting.clone();
        request[field] = invalid;
        assert_eq!(
            write_monitoring(address, SET_MONITORING, request).await,
            400,
            "{field}"
        );
    }
    let mut missing_note = setting.clone();
    missing_note.as_object_mut().unwrap().remove("note");
    assert_eq!(
        write_monitoring(address, SET_MONITORING, missing_note).await,
        400
    );
    setting["repository"] = json!("github.com/Owner/Unmanaged");
    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting.clone()).await,
        204
    );
    setting["repository"] = json!("github.com/owner/other");
    assert_eq!(
        write_monitoring(address, SET_MONITORING, setting).await,
        404
    );
    let response = overview(address).await;
    assert_eq!(overview_entry(&response, repository), entry);
}

async fn register_retired_rules(address: SocketAddr, pool: &PgPool) {
    let rules = json!([
        {"source": "github.com/example/rules", "path": ".please/checks", "id": "old-rule",
         "version": "1.0", "kind": "check", "name": "Retired zebra check"},
        {"source": "github.com/example/rules", "path": ".please/checks", "id": "old-rule",
         "version": "2.0", "kind": "check", "name": "Retired check"},
        {"source": "github.com/example/rules", "path": ".please/checks", "id": "local",
         "version": "1.0", "kind": "check"}
    ]);
    let digests = seed_checks(pool, rules.as_array().unwrap()).await;
    let retired = json!({
        "source": SET_SOURCE, "path": ".", "id": "retired", "version": "1.0",
        "definition": {}, "members": [{
            "source": rules[0]["source"], "path": rules[0]["path"], "id": "old-rule",
            "version": "1.0", "digest": digests[0], "enabled": true
        }]
    });
    register_for_compliance(
        address,
        "/v1/rule-set-registrations",
        json!({"sender": "ci", "commit": COMMIT, "sets": [retired]}),
    )
    .await;
}

async fn registry_ids(address: SocketAddr, path: &str) -> Vec<(String, bool)> {
    let (status, body) = read_json(address, path.to_owned()).await;
    assert_eq!(status, 200, "{body}");
    body.as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["id"].as_str().unwrap().to_owned(),
                entry["archived"].as_bool().unwrap(),
            )
        })
        .collect()
}

// @verifies REQ-0029, REQ-0038, REQ-0075: sets nobody binds and their rules are archived.
#[tokio::test(flavor = "multi_thread")]
async fn registry_reads_derive_archived_sets_and_rules() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let rules = register_compliance_rules(address, &pool).await;
    register_retired_rules(address, &pool).await;
    ingest(
        address,
        compliance_evidence(
            "github.com/owner/bound",
            &["check"],
            &[set_binding("baseline", "1.0", &["check"])],
            &rules,
            &["PASS"; 5],
        ),
    )
    .await;

    let sets = |id: &str, archived| (id.to_owned(), archived);
    assert_eq!(
        registry_ids(address, "/v1/rule-sets").await,
        vec![sets("baseline", false)]
    );
    assert_eq!(
        registry_ids(address, "/v1/rule-sets?include_archived=false").await,
        vec![sets("baseline", false)]
    );
    assert_eq!(
        registry_ids(address, "/v1/rule-sets?include_archived=true").await,
        vec![
            sets("baseline", false),
            sets("retired", true),
            sets("secondary", true)
        ]
    );

    let active: Vec<_> = [
        "local", "member-0", "member-1", "member-2", "member-3", "member-4",
    ]
    .map(|id| (id.to_owned(), false))
    .into();
    assert_eq!(registry_ids(address, "/v1/rules").await, active);
    let mut everything = active;
    everything.push(("old-rule".to_owned(), true));
    assert_eq!(
        registry_ids(address, "/v1/rules?include_archived=true").await,
        everything
    );

    for malformed in [
        "/v1/rules?include_archived=yes",
        "/v1/rule-sets?include_archived=1",
        "/v1/rules?include_archived=true&include_archived=false",
        "/v1/rules?q=",
        "/v1/rules?q=a&q=b",
        "/v1/rule-sets?q=zebra",
    ] {
        assert_eq!(read(address, malformed).await.0, 400, "{malformed}");
    }
}

// @verifies REQ-0029, REQ-0075: the search covers every registered version of a rule.
#[tokio::test(flavor = "multi_thread")]
async fn rule_search_finds_old_versions_and_names_the_matching_one() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    register_retired_rules(address, &pool).await;
    let search = |query: &str| format!("/v1/rules?include_archived=true&q={query}");

    let (_, found) = read_json(address, search("ZEBRA")).await;
    let found = found.as_array().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["id"], "old-rule");
    assert_eq!(found[0]["version"], "1.0");
    assert_eq!(found[0]["latest_version"], "2.0");
    assert_eq!(found[0]["name"], "Retired zebra check");
    assert_eq!(found[0]["archived"], true);
    assert_eq!(
        read_json(address, "/v1/rules?q=zebra".to_owned()).await,
        (200, json!([]))
    );

    let (_, found) = read_json(address, search("retired")).await;
    assert_eq!(found[0]["version"], "2.0");
    assert!(found[0].get("latest_version").is_none());

    let (_, found) = read_json(address, search("old-rule")).await;
    assert_eq!(found[0]["version"], "2.0");

    let (_, first) = read_json(
        address,
        "/v1/rules?include_archived=true&q=e&limit=1".into(),
    )
    .await;
    let cursor = json!({
        "source": first[0]["source"], "path": first[0]["path"], "id": first[0]["id"],
        "version": first[0]["version"], "scan": first[0]["scan"],
    });
    let (status, second) = read_json(
        address,
        format!(
            "/v1/rules?include_archived=true&q=e&limit=1&before={}",
            form_urlencoded::byte_serialize(cursor.to_string().as_bytes()).collect::<String>()
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_ne!(first[0]["id"], second[0]["id"]);
}

// @verifies REQ-0040, REQ-0041: only members that apply at check count toward completeness.
#[tokio::test(flavor = "multi_thread")]
async fn rule_set_completeness_counts_only_members_that_apply_at_check() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_open_service(pool.clone()).await;
    let rules = register_compliance_rules(address, &pool).await;
    let mut checks = Vec::new();
    for check in &rules[..4] {
        let mut rule = check.rule().clone();
        rule["id"] = json!(format!("applies-{}", rule["id"].as_str().unwrap()));
        checks.push(RegisteredCheck::seed(&pool, rule, COMMIT).await);
    }
    let member = |index: usize, facts: Value| {
        let mut member = checks[index].member(true);
        member
            .as_object_mut()
            .unwrap()
            .extend(facts.as_object().unwrap().clone());
        member
    };
    let facts = |index: usize| match index {
        0 => json!({"execution_points": ["commit-msg", "check"]}),
        1 => json!({"execution_points": ["commit-msg"]}),
        2 => json!({"execution_points": ["check"], "file_change_triggers": true}),
        _ => json!({"execution_points": ["check"], "file_change_triggers": false}),
    };
    let members: Vec<Value> = (0..4).map(|index| member(index, facts(index))).collect();
    let legacy: Vec<Value> = members[..2]
        .iter()
        .map(|member| {
            let mut member = member.clone();
            member
                .as_object_mut()
                .unwrap()
                .retain(|key, _| !key.starts_with("execution_") && !key.starts_with("file_"));
            member
        })
        .collect();
    let sets: Vec<Value> = [("applies", &members[..]), ("fail-fast", &members[..]), ("legacy", &legacy[..])]
        .iter()
        .map(|(id, members)| json!({"source": SET_SOURCE, "path": ".", "id": id, "version": "1.0", "definition": {}, "members": members}))
        .collect();
    register_for_compliance(
        address,
        "/v1/rule-set-registrations",
        json!({"sender": "ci", "commit": COMMIT, "sets": sets}),
    )
    .await;

    let report = |repository: &str, set: &str, rules: &[RegisteredCheck], statuses: &[&str]| {
        compliance_evidence(
            repository,
            &["check"],
            &[set_binding(set, "1.0", &["check"])],
            rules,
            statuses,
        )
    };
    for (repository, set, results, statuses) in [
        (
            "github.com/o/applies",
            "applies",
            vec![0, 3],
            vec!["PASS", "PASS"],
        ),
        (
            "github.com/o/fail-fast",
            "fail-fast",
            vec![0, 2, 3],
            vec!["PASS", "NOT_RUN", "NOT_RUN"],
        ),
        ("github.com/o/legacy", "legacy", vec![0], vec!["PASS"]),
    ] {
        let results: Vec<_> = results.iter().map(|&index| checks[index].clone()).collect();
        ingest(address, report(repository, set, &results, &statuses)).await;
    }

    let failure = |index: usize, status: &str| {
        let rule = checks[index].rule();
        json!({"source": rule["source"], "path": rule["path"],
               "id": rule["id"], "version": "1.0", "status": status})
    };
    let entry = |repository: &str, complete: bool, failures: Vec<Value>| {
        json!({"repository": repository, "version": "1.0", "registered": true,
               "complete": complete, "non_passing_members": failures})
    };
    for (set, expected) in [
        ("applies", entry("github.com/o/applies", true, vec![])),
        (
            "fail-fast",
            entry("github.com/o/fail-fast", false, vec![failure(3, "NOT_RUN")]),
        ),
        (
            "legacy",
            entry("github.com/o/legacy", false, vec![failure(1, "NOT_RUN")]),
        ),
    ] {
        let uri = format!("/v1/rule-sets/compliance?source={SET_SOURCE}&path=.&id={set}");
        assert_eq!(
            compliance(address, uri).await,
            (200, json!([expected])),
            "{set}"
        );
    }
    let (status, completed) = read_json(address, COMPLETED_SETS.to_string()).await;
    assert_eq!(status, 200);
    assert_eq!(
        completed,
        json!([{"repository": "github.com/o/applies", "sets": [
            {"source": SET_SOURCE, "path": ".", "id": "applies", "version": "1.0", "name": "applies"}
        ]}])
    );
}

async fn newest_by_point(address: SocketAddr, repository: &str) -> Vec<Value> {
    let path = format!(
        "/v1/attestations/newest-by-point?repository={}",
        repository.replace('/', "%2F")
    );
    let (status, body) = read_json(address, path).await;
    assert_eq!(status, 200);
    body.as_array().expect("an array").clone()
}

fn without_commit(mut body: Value, context: Option<&str>) -> Value {
    let attestation = body["attestation"].as_object_mut().expect("attestation");
    attestation.remove("commit");
    attestation.insert("overall".into(), json!("PASS"));
    if let Some(context) = context {
        attestation.insert("context".into(), json!(context));
    }
    body
}

fn entry_keys(entries: &[Value]) -> Vec<(Option<&str>, Option<&str>)> {
    entries
        .iter()
        .map(|entry| {
            (
                entry.get("execution_point").and_then(Value::as_str),
                entry.get("context").and_then(Value::as_str),
            )
        })
        .collect()
}

// @verifies REQ-0085: a run without a commit is the newest of its execution point and context.
// @verifies REQ-0085: a newer run replaces an older one of the same point and context.
#[tokio::test(flavor = "multi_thread")]
async fn newest_by_point_returns_runs_without_a_commit_and_the_newest_of_each() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/o/a";
    let older = without_commit(envelope(repository, &["pre-commit"], COMMIT, &[]), None);
    ingest(address, older).await;
    let newest = ingest(
        address,
        without_commit(envelope(repository, &["pre-commit"], COMMIT, &[]), None),
    )
    .await;
    ingest(address, envelope(repository, &["ci"], &commit('1'), &[])).await;

    let entries = newest_by_point(address, repository).await;

    assert_eq!(
        entry_keys(&entries),
        [(Some("ci"), None), (Some("pre-commit"), None)]
    );
    assert_eq!(entries[1]["id"], newest);
    assert!(entries[1].get("commit").is_none());
    assert_eq!(entries[0]["commit"], commit('1'));
    assert_eq!(entries[1]["result_count"], 0);
}

// @verifies REQ-0085: a point reported in two contexts yields two entries, the one without context first.
#[tokio::test(flavor = "multi_thread")]
async fn newest_by_point_separates_contexts() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/o/a";
    for context in [Some("linux"), Some("windows"), None, Some("linux")] {
        ingest(
            address,
            without_commit(envelope(repository, &["pre-commit"], COMMIT, &[]), context),
        )
        .await;
    }

    let entries = newest_by_point(address, repository).await;

    assert_eq!(
        entry_keys(&entries),
        [
            (Some("pre-commit"), None),
            (Some("pre-commit"), Some("linux")),
            (Some("pre-commit"), Some("windows")),
        ]
    );
}

// @verifies REQ-0085: an attestation with two execution points appears under both.
// @verifies REQ-0085: runs without an execution point form their own group, listed first.
#[tokio::test(flavor = "multi_thread")]
async fn newest_by_point_counts_an_attestation_for_each_point_and_groups_runs_without_one() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/o/a";
    let both = ingest(
        address,
        envelope(repository, &["pre-push", "ci"], &commit('1'), &[]),
    )
    .await;
    let none = ingest(address, envelope(repository, &[], &commit('2'), &[])).await;

    let entries = newest_by_point(address, repository).await;

    assert_eq!(
        entry_keys(&entries),
        [(None, None), (Some("ci"), None), (Some("pre-push"), None)]
    );
    assert_eq!(entries[0]["id"], none);
    assert_eq!(entries[1]["id"], both);
    assert_eq!(entries[2]["id"], both);
    assert_eq!(entries[2]["execution_points"], json!(["pre-push", "ci"]));
}

// @verifies REQ-0085: only the named repository is read.
// @verifies REQ-0080: a repository the viewer cannot see reads as one without attestations.
#[tokio::test(flavor = "multi_thread")]
async fn newest_by_point_covers_the_named_visible_repository() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let hidden = start_service(pool.clone()).await;
    ingest(
        hidden,
        envelope("github.com/o/c", &["ci"], &commit('3'), &[]),
    )
    .await;
    let address = start_open_service(pool).await;
    ingest(
        address,
        envelope("github.com/o/a", &["ci"], &commit('1'), &[]),
    )
    .await;
    ingest(
        address,
        envelope("github.com/o/b", &["ci"], &commit('2'), &[]),
    )
    .await;

    assert_eq!(newest_by_point(address, "github.com/o/a").await.len(), 1);
    assert_eq!(
        newest_by_point(address, "github.com/o/unknown").await,
        Vec::<Value>::new()
    );
    assert_eq!(
        newest_by_point(address, "github.com/o/c").await,
        Vec::<Value>::new()
    );
}

// @verifies REQ-0085: the repository parameter is required and nothing else is accepted.
#[tokio::test(flavor = "multi_thread")]
async fn newest_by_point_rejects_invalid_queries() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let base = "/v1/attestations/newest-by-point";

    for query in [
        "",
        "?repository=",
        "?repository=a%00b",
        "?repository=a&repository=b",
        "?repository=a&limit=1",
        "?other=a",
    ] {
        assert_eq!(read_json(address, format!("{base}{query}")).await.0, 400);
    }
}

// @verifies REQ-0085: the read is served by the index created for it.
#[tokio::test(flavor = "multi_thread")]
async fn newest_by_point_plan_uses_the_dedicated_index() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    sqlx::raw_sql(
        "insert into attestations
             (id, repository, sender, execution_points, context, overall, schema_version, document, received_at,
              repository_id)
         select gen_random_uuid(), 'github.com/o/' || (n % 600), 'ci', array['pre-commit'],
                (n % 3)::text, 'PASS', 1, '{}', now() - make_interval(secs => n),
                identify_repository('github.com/o/' || (n % 600))
         from generate_series(1, 60000) n;
         ",
    )
    .execute(&pool)
    .await
    .expect("seed attestations");

    sqlx::raw_sql("vacuum analyze attestations")
        .execute(&pool)
        .await
        .expect("vacuum");
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "explain {}",
        database::NEWEST_BY_POINT_WINNERS
    )))
    .bind("github.com/o/1")
    .bind(1_i64)
    .bind(3600.0_f64)
    .fetch_all(&pool)
    .await
    .expect("explain");

    let plan = plan.join("\n");
    assert!(
        plan.contains("attestations_repository_context_recent_idx"),
        "{plan}"
    );
}

const V1_DIGEST: &str =
    "v1:sha256:1111111111111111111111111111111111111111111111111111111111111111";
const V1_OTHER_DIGEST: &str =
    "v1:sha256:2222222222222222222222222222222222222222222222222222222222222222";

async fn seed_v1_check(pool: &PgPool, id: &str, version: &str) {
    sqlx::query(
        "insert into rule_registrations
             (source, path, id, version, kind, digest, sender, commit_sha)
         values ('github.com/example/rules', 'checks', $1, $2, 'check', $3, 'ci', $4)",
    )
    .bind(id)
    .bind(version)
    .bind(V1_DIGEST)
    .bind(COMMIT)
    .execute(pool)
    .await
    .expect("seed a scheme 1 registration");
}

fn check_rule(id: &str) -> Value {
    json!({
        "source": "github.com/example/rules",
        "path": "checks",
        "id": id,
        "version": "1.0",
    })
}

// @verifies REQ-0030: a scheme 2 version returns its definition and manifests, a scheme 1 version omits them.
#[tokio::test(flavor = "multi_thread")]
async fn rule_versions_expose_definition_and_file_manifest_of_scheme_2() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let rule = check_rule("lint");
    seed_v1_check(&pool, "lint", "0.9").await;
    seed_v2_check(&pool, &rule, COMMIT).await;
    sqlx::query(
        "update rule_registrations set definition = $1::text::json, file_manifest = $2::text::json
         where id = 'lint' and version = '1.0'",
    )
    .bind(r#"{"run":"cargo clippy"}"#)
    .bind(r#"{"files":{"lint.toml":"abc"},"shared_files":{"shared/common.toml":"def"}}"#)
    .execute(&pool)
    .await
    .unwrap();
    let before: i64 = sqlx::query_scalar("select count(*) from rule_registrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let address = start_open_service(pool.clone()).await;

    let query = "source=github.com%2Fexample%2Frules&path=checks&id=lint";
    let (status, body) = read_json(address, format!("/v1/rules/detail?{query}")).await;
    assert_eq!(status, 200);
    let versions = body.as_array().unwrap();
    assert_eq!(versions.len(), 2);
    for field in ["definition", "files", "shared_files"] {
        assert!(versions[0].get(field).is_none(), "{field}");
    }
    assert_eq!(versions[1]["definition"], json!({"run": "cargo clippy"}));
    assert_eq!(versions[1]["files"], json!({"lint.toml": "abc"}));
    assert_eq!(
        versions[1]["shared_files"],
        json!({"shared/common.toml": "def"})
    );
    let schema: Value =
        serde_json::from_str(include_str!("../why/contracts/read/rule.schema.json")).unwrap();
    let list_schema: Value =
        serde_json::from_str(include_str!("../why/contracts/read/rules.schema.json")).unwrap();
    let registry = jsonschema::Registry::new()
        .add("https://ledger.example/rules.schema.json", list_schema)
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::draft202012::options()
        .with_base_uri("https://ledger.example/rule.schema.json")
        .with_registry(&registry)
        .build(&schema)
        .unwrap()
        .validate(&body)
        .unwrap();
    let after: i64 = sqlx::query_scalar("select count(*) from rule_registrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}

// @verifies REQ-0028: verification compares digests only within the digest scheme of the registration.
#[tokio::test(flavor = "multi_thread")]
async fn verification_ignores_registrations_of_another_digest_scheme() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let v2_rule = check_rule("v2-registered");
    let v2_digest = seed_v2_check(&pool, &v2_rule, COMMIT).await;
    seed_v1_check(&pool, "v1-registered", "1.0").await;
    let address = start_open_service(pool).await;

    let other_v2 = format!("v2:sha256:{}", "3".repeat(64));
    let results = [
        ("v2-registered", V1_DIGEST),
        ("v2-registered", v2_digest.as_str()),
        ("v2-registered", other_v2.as_str()),
        ("v1-registered", v2_digest.as_str()),
        ("v1-registered", V1_DIGEST),
        ("v1-registered", V1_OTHER_DIGEST),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (id, digest))| check_result(index, "PASS", &check_rule(id), digest))
    .collect::<Vec<_>>();
    let report = attestation_with_results("github.com/example/consumer", &["ci"], COMMIT, &results);
    let id = ingest(address, report).await;

    let (status, attestation) = read_json(address, format!("/v1/attestations/{id}")).await;
    assert_eq!(status, 200);
    let unregistered = json!({"status": "unverified", "reason": "unregistered"});
    let mismatch = json!({"status": "unverified", "reason": "mismatch"});
    let verified = json!({"status": "verified"});
    let verifications: Vec<Value> = attestation["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["verification"].clone())
        .collect();
    assert_eq!(
        verifications,
        [
            unregistered.clone(),
            verified.clone(),
            mismatch.clone(),
            unregistered,
            verified,
            mismatch
        ]
    );
}

// @verifies REQ-0064: the list, the detail and the commit detail return the stored authentication method of the sender, and null for an attestation that records none.
#[tokio::test]
async fn attestation_reads_return_the_authentication_method_of_the_sender() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let mut stored = Vec::new();
    for method in [json!("api_key"), json!("github_oidc"), Value::Null] {
        let mut report = envelope(repository, &["check"], COMMIT, &[]);
        if !method.is_null() {
            report["auth_method"] = method.clone();
        }
        stored.push((ingest(address, report).await, method));
    }

    let (status, page) = read_json(address, "/v1/attestations".into()).await;
    assert_eq!(status, 200);
    let (status, commit) = read_json(
        address,
        format!("{COMMIT_DETAIL}?repository={repository}&commit={COMMIT}"),
    )
    .await;
    assert_eq!(status, 200);
    let method_of = |entries: &Value, id: &str| {
        entries
            .as_array()
            .expect("a list")
            .iter()
            .find(|entry| entry["id"] == id)
            .and_then(|entry| entry.get("auth_method"))
            .cloned()
    };
    for (id, method) in &stored {
        assert_eq!(method_of(&page, id).as_ref(), Some(method), "list {id}");
        assert_eq!(method_of(&commit, id).as_ref(), Some(method), "commit {id}");
        let (status, detail) = read_json(address, format!("/v1/attestations/{id}")).await;
        assert_eq!(status, 200);
        assert_eq!(detail.get("auth_method"), Some(method), "detail {id}");
    }
}

// @verifies REQ-0017: the detail returns the stored address of the CI run, and null without one.
#[tokio::test]
async fn attestation_detail_returns_the_ci_run_address() {
    let postgres = migrated_postgres().await;
    let address = start_open_service(migrated_pool(&postgres).await).await;
    let repository = "github.com/owner/project";
    let run = "https://ci.example/owner/project/runs/42";
    let mut report = envelope(repository, &["check"], COMMIT, &[]);
    report["ci_run_url"] = json!(run);
    let with = ingest(address, report).await;
    let without = ingest(address, envelope(repository, &["check"], COMMIT, &[])).await;
    for (id, expected) in [(with, json!(run)), (without, Value::Null)] {
        let (status, detail) = read_json(address, format!("/v1/attestations/{id}")).await;
        assert_eq!(status, 200);
        assert_eq!(detail.get("ci_run_url"), Some(&expected), "{id}");
    }
}

/// Syncs the repositories of `owner` with the given permission of the viewer, or none for a
/// repository only another user can see.
async fn sync_owner(
    address: SocketAddr,
    owner: &str,
    completed_at: chrono::DateTime<chrono::Utc>,
    repositories: &[(&str, Option<&str>)],
) {
    let inventory: Vec<_> = repositories
        .iter()
        .map(|(name, permission)| {
            let users = match permission {
                Some(permission) => vec![user(1, permission, false), user(2, "admin", false)],
                None => vec![user(2, "admin", false)],
            };
            inventory_entry(name, false, &access("all", completed_at, &users))
        })
        .collect();
    post_sync(
        address,
        &format!("{owner}/*"),
        completed_at,
        &inventory,
        &[],
    )
    .await;
}

/// The identifiers that all pages of the history read return, one attestation per page.
async fn all_history_pages(address: SocketAddr, query: &str) -> Vec<String> {
    let mut ids = Vec::new();
    loop {
        let before = ids
            .last()
            .map_or_else(String::new, |id: &String| format!("&before={id}"));
        let page = history_ids(address, &format!("?limit=1&{query}{before}")).await;
        if page.is_empty() {
            return ids;
        }
        ids.extend(page);
    }
}

async fn history_total(address: SocketAddr, query: &str) -> Value {
    let (status, body) = read_json(address, format!("/v1/attestations/count?{query}")).await;
    assert_eq!(status, 200, "{query}: {body}");
    let schema: Value = serde_json::from_str(include_str!(
        "../why/contracts/read/attestation-count.schema.json"
    ))
    .unwrap();
    assert!(jsonschema::is_valid(&schema, &body), "{body}");
    body["total"].clone()
}

struct ScopedHistory {
    address: SocketAddr,
    pool: PgPool,
    ids: std::collections::HashMap<&'static str, String>,
}

/// acme/pushed and other/pushed are the viewer's, acme/pulled is visible but not the viewer's,
/// acme/gone was the viewer's until it was deleted, and hidden/secret is not visible. Each
/// has one attestation from `ci`, and acme/pushed has one from a hook as well.
async fn scoped_history(postgres: &support::migrated::TestDatabase) -> ScopedHistory {
    let pool = migrated_pool(postgres).await;
    let address = start_service(pool.clone()).await;
    let synced = sync_now() - chrono::Duration::minutes(2);
    sync_owner(
        address,
        "acme",
        synced,
        &[
            ("pushed", Some("push")),
            ("pulled", Some("pull")),
            ("gone", Some("admin")),
        ],
    )
    .await;
    sync_owner(address, "other", synced, &[("pushed", Some("maintain"))]).await;
    sync_owner(address, "hidden", synced, &[("secret", None)]).await;
    let mut ids = std::collections::HashMap::new();
    for (key, repository) in [
        ("acme/pushed", "github.com/acme/pushed"),
        ("acme/pulled", "github.com/acme/pulled"),
        ("acme/gone", "github.com/acme/gone"),
        ("other/pushed", "github.com/other/pushed"),
        ("hidden/secret", "github.com/hidden/secret"),
    ] {
        ids.insert(
            key,
            ingest(address, envelope(repository, &["ci"], COMMIT, &[])).await,
        );
    }
    ids.insert(
        "acme/pushed hook",
        ingest(address, pre_commit_report("github.com/acme/pushed")).await,
    );
    sync_owner(
        address,
        "acme",
        sync_now() - chrono::Duration::minutes(1),
        &[("pushed", Some("push")), ("pulled", Some("pull"))],
    )
    .await;
    ScopedHistory { address, pool, ids }
}

impl ScopedHistory {
    /// The identifiers of the named attestations, newest first.
    fn newest_first(&self, keys: &[&str]) -> Vec<String> {
        let mut ids: Vec<String> = keys.iter().map(|key| self.ids[key].clone()).collect();
        ids.sort_unstable_by(|left, right| right.cmp(left));
        ids
    }

    async fn receive_on(&self, key: &str, received_at: chrono::DateTime<chrono::Utc>) {
        sqlx::query("update attestations set received_at = $1 where id = $2::uuid")
            .bind(received_at)
            .bind(&self.ids[key])
            .execute(&self.pool)
            .await
            .expect("set the receipt time");
    }
}

const ACME: &str = "platform=github&host=github.com&owner=acme";
const PERIOD_ALL: &str = "from=2026-01-01&to=";

fn all_days() -> String {
    format!("{PERIOD_ALL}{}", chrono::Utc::now().date_naive())
}

// @verifies REQ-0152: the organization and mine filters select the visible attestations of that owner's repositories and of the viewer's own repositories, combined with each other and with the existing filters, on every page; an owner or repository the viewer cannot see, a deleted one included, answers as an unknown one.
// @verifies REQ-0153: the count equals the number of summaries that all pages return for the same filters.
#[tokio::test]
async fn history_filters_by_organization_and_the_viewers_repositories() {
    let postgres = migrated_postgres().await;
    let history = scoped_history(&postgres).await;
    let address = history.address;
    let days = all_days();
    for (query, expected) in [
        (
            ACME.to_string(),
            &["acme/pushed", "acme/pulled", "acme/pushed hook"][..],
        ),
        (
            "mine=true".to_string(),
            &["acme/pushed", "other/pushed", "acme/pushed hook"][..],
        ),
        (
            format!("{ACME}&mine=true"),
            &["acme/pushed", "acme/pushed hook"][..],
        ),
        (
            format!("{ACME}&mine=true&execution_point=ci"),
            &["acme/pushed"][..],
        ),
        (
            "platform=github&host=GitHub.com&owner=ACME&execution_point=pre-commit".to_string(),
            &["acme/pushed hook"][..],
        ),
        (
            String::new(),
            &[
                "acme/pushed",
                "acme/pulled",
                "other/pushed",
                "acme/pushed hook",
            ][..],
        ),
    ] {
        let expected = history.newest_first(expected);
        assert_eq!(
            history_ids(address, &format!("?{query}")).await,
            expected,
            "{query}"
        );
        assert_eq!(
            all_history_pages(address, &query).await,
            expected,
            "{query}"
        );
        assert_eq!(
            history_total(address, &format!("{query}&{days}")).await,
            json!(expected.len()),
            "{query}"
        );
    }
    for query in [
        "platform=github&host=github.com&owner=hidden",
        "platform=github&host=github.com&owner=unknown",
        "repository=github.com%2Fhidden%2Fsecret",
        "repository=github.com%2Funknown%2Fsecret",
        "repository=github.com%2Facme%2Fgone",
    ] {
        assert_eq!(
            history_ids(address, &format!("?{query}")).await,
            Vec::<String>::new()
        );
        assert_eq!(
            history_total(address, &format!("{query}&{days}")).await,
            json!(0),
            "{query}"
        );
    }
}

// @verifies REQ-0152: the period selects the attestations received on its UTC days, the first and the last day included, on every page and with the other filters.
// @verifies REQ-0153: the count over a period equals the number of summaries of all pages.
#[tokio::test]
async fn history_filters_by_the_days_of_receipt() {
    let postgres = migrated_postgres().await;
    let history = scoped_history(&postgres).await;
    let address = history.address;
    let today = chrono::Utc::now().date_naive();
    let midnight = |days: i64| {
        (today + chrono::Duration::days(days))
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc()
    };
    let just_before = |days: i64| midnight(days) - chrono::Duration::microseconds(1);
    history.receive_on("acme/pulled", just_before(-3)).await;
    history.receive_on("acme/pushed", midnight(-3)).await;
    history.receive_on("other/pushed", just_before(-1)).await;
    history.receive_on("acme/gone", midnight(-1)).await;
    history.receive_on("acme/pushed hook", midnight(-2)).await;

    let period = format!(
        "from={}&to={}",
        today - chrono::Duration::days(3),
        today - chrono::Duration::days(2)
    );
    for (query, expected) in [
        (
            period.clone(),
            &["acme/pushed", "other/pushed", "acme/pushed hook"][..],
        ),
        (
            format!("{period}&{ACME}"),
            &["acme/pushed", "acme/pushed hook"][..],
        ),
        (
            format!("{period}&mine=true&overall=PASS"),
            &["acme/pushed", "other/pushed"][..],
        ),
        (
            format!("from={}&to={}", today - chrono::Duration::days(1), today),
            &[][..],
        ),
    ] {
        let expected = history.newest_first(expected);
        assert_eq!(
            all_history_pages(address, &query).await,
            expected,
            "{query}"
        );
        assert_eq!(
            history_total(address, &query).await,
            json!(expected.len()),
            "{query}"
        );
    }
}

// @verifies REQ-0152, REQ-0153: an incomplete organization, another value of mine, an incomplete or invalid period and a repeated parameter answer 400 on both reads; the count also requires the period and takes no paging.
#[tokio::test]
async fn history_scope_and_count_reject_invalid_parameters() {
    let postgres = migrated_postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    let today = chrono::Utc::now().date_naive();
    let tomorrow = today + chrono::Duration::days(1);
    let longest = format!("from={}&to={today}", today - chrono::Duration::days(399));
    let too_long = format!("from={}&to={today}", today - chrono::Duration::days(400));
    let days = all_days();
    assert_eq!(
        history_ids(address, &format!("?{longest}")).await,
        Vec::<String>::new()
    );
    assert_eq!(history_total(address, &longest).await, json!(0));
    for query in [
        "platform=github".to_string(),
        "platform=github&host=github.com".to_string(),
        "host=github.com&owner=acme".to_string(),
        "platform=GitHub&host=github.com&owner=acme".to_string(),
        "platform=github&host=&owner=acme".to_string(),
        format!("{ACME}&owner=acme"),
        "mine=false".to_string(),
        "mine=TRUE".to_string(),
        "mine=".to_string(),
        "mine=true&mine=true".to_string(),
        too_long,
        format!("from={tomorrow}&to={tomorrow}"),
        format!("from={today}&to={}", today - chrono::Duration::days(1)),
        "from=2026-02-30&to=2026-03-01".to_string(),
        "from=2026-3-01&to=2026-03-02".to_string(),
        format!("{days}&from=2026-01-01"),
    ] {
        let with_period = if query.contains("from=") {
            query.clone()
        } else {
            format!("{query}&{days}")
        };
        assert_eq!(
            read_json(address, format!("/v1/attestations?{query}"))
                .await
                .0,
            400,
            "{query}"
        );
        assert_eq!(
            read_json(address, format!("/v1/attestations/count?{with_period}"))
                .await
                .0,
            400,
            "{with_period}"
        );
    }
    for query in [format!("from={today}"), format!("to={today}")] {
        for path in ["/v1/attestations", "/v1/attestations/count"] {
            assert_eq!(
                read_json(address, format!("{path}?{query}")).await.0,
                400,
                "{path}?{query}"
            );
        }
    }
    for query in [
        String::new(),
        ACME.to_string(),
        format!("{days}&limit=10"),
        format!("{days}&before={SMALLEST}"),
    ] {
        assert_eq!(
            read_json(address, format!("/v1/attestations/count?{query}"))
                .await
                .0,
            400,
            "{query}"
        );
    }
}

// @verifies REQ-0059, REQ-0080: the latest check of an entry names the first 10 rules that failed or
// errored, errors first, with their number, and a hidden repository names none.
#[tokio::test]
async fn the_overview_names_the_failed_rules_of_the_latest_check() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let repository = "github.com/owner/failing";
    let mut statuses = vec!["PASS", "FAIL", "WARN", "NOT_RUN", "ERROR"];
    statuses.extend(["FAIL"; 10]);
    let mut check = envelope(repository, &["check"], COMMIT, &statuses);
    check["attestation"]["overall"] = json!("FAIL");
    check["attestation"]["results"][4]["rule"] = json!({
        "source": "github.com/standards/rules", "path": "checks", "id": "lint", "version": "1.2",
        "digest": "sha256:rule"
    });
    ingest(address, envelope(repository, &["check"], COMMIT, &["FAIL"])).await;
    ingest(address, check.clone()).await;
    ingest(
        address,
        envelope(repository, &["pre-push"], COMMIT, &["ERROR"]),
    )
    .await;
    let now = database_now(&pool).await;
    sync_at(address, "owner/*", now, &[("failing", false)], &[]).await;

    let response = overview(address).await;
    let failed = &overview_entry(&response, repository)["latest_check"]["failed_rules"];
    assert_eq!(failed["total"], 12);
    let entries = failed["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 10);
    assert_eq!(
        entries[0],
        json!({
            "source": "github.com/standards/rules", "path": "checks", "id": "lint",
            "version": "1.2", "status": "ERROR"
        })
    );
    assert_eq!(
        entries[1],
        json!({
            "source": "", "path": "", "id": check["attestation"]["results"][1]["id"],
            "version": "", "status": "FAIL"
        })
    );
    let (status, foreign) = tokio::task::spawn_blocking(move || {
        support::http_get_as::get_as(address, OVERVIEW, &[("X-Viewer-Id", "999")])
    })
    .await
    .expect("the read finishes");
    assert_eq!(status, 200);
    let foreign: Value = serde_json::from_str(&foreign).expect("overview JSON");
    assert_eq!(foreign["repositories"], json!([]));
}
