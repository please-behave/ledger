mod support {
    pub mod envelope;
    pub mod http_get;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod kept_requirements;
    pub mod migrated;
    pub mod normalized_policies;
    pub mod open_repositories;
    pub mod postgres;
    pub mod registered_checks;
    pub mod registered_rules;
}

use chrono::{DateTime, SecondsFormat, SubsecRound, TimeDelta, Utc};
use ledger::config::OverviewConfig;
use ledger::{backfill, http, repository_days};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::envelope::attestation_with_results;
use support::http_get::get;
use support::http_post::post;
use support::kept_requirements::keep_policy_requirements;
use support::migrated::{migrated_pool, migrated_postgres};
use support::normalized_policies::normalize_policy_states;
use support::open_repositories::open_repositories;
use support::registered_checks::{RegisteredCheck, attestation_envelope, check_result};
use support::registered_rules::check_digest;
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const SET_SOURCE: &str = "github.com/example/sets";
const COMPLIANCE: &str =
    "/v1/rule-sets/compliance?source=github.com%2Fexample%2Fsets&path=.&id=baseline";
const COMPLETED: &str = "/v1/repositories/completed-rule-sets";

async fn start_service(pool: PgPool) -> SocketAddr {
    open_repositories(&pool).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn post_json(address: SocketAddr, route: &'static str, body: Value) -> (u16, Value) {
    let (status, body) =
        tokio::task::spawn_blocking(move || post(address, route, &body.to_string()))
            .await
            .expect("the request finishes");
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn read_json(address: SocketAddr, path: &'static str) -> Value {
    let (status, body) = tokio::task::spawn_blocking(move || get(address, path))
        .await
        .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).expect("a JSON body")
}

fn rule(index: usize) -> Value {
    json!({
        "source": "github.com/example/rules", "path": ".please/checks",
        "id": format!("member-{index}"), "version": "1.0", "kind": "check"
    })
}

async fn seed_rules(pool: &PgPool, count: usize) -> Vec<RegisteredCheck> {
    let mut checks = Vec::new();
    for index in 0..count {
        checks.push(RegisteredCheck::seed(pool, rule(index), COMMIT).await);
    }
    checks
}

async fn register_set(address: SocketAddr, checks: &[RegisteredCheck], name: &str) -> (u16, Value) {
    register_members(
        address,
        checks.iter().map(|check| check.member(true)).collect(),
        name,
    )
    .await
}

/// Registers the set with the first check declaring file-change triggers and the others none.
async fn register_triggered_set(address: SocketAddr, checks: &[RegisteredCheck]) {
    let members = checks
        .iter()
        .enumerate()
        .map(|(index, check)| {
            let mut member = check.member(true);
            member["file_change_triggers"] = json!(index == 0);
            member
        })
        .collect();
    let (status, receipt) = register_members(address, members, "Baseline").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["outcome"], "created", "{receipt}");
}

async fn register_members(address: SocketAddr, members: Vec<Value>, name: &str) -> (u16, Value) {
    let set = json!({
        "source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0",
        "name": name, "definition": {}, "members": members
    });
    post_json(
        address,
        "/v1/rule-set-registrations",
        json!({"sender": "ci", "commit": COMMIT, "sets": [set]}),
    )
    .await
}

async fn attest(
    address: SocketAddr,
    repository: &str,
    checks: &[RegisteredCheck],
    statuses: &[&str],
) -> String {
    let report = attestation_envelope(repository, &["check"], COMMIT, checks, statuses);
    attest_with_set(address, report).await
}

async fn attest_received_at(
    address: SocketAddr,
    received_at: DateTime<Utc>,
    repository: &str,
    checks: &[RegisteredCheck],
    statuses: &[&str],
) -> String {
    let mut report = attestation_envelope(repository, &["check"], COMMIT, checks, statuses);
    report["received_at"] = json!(received_at);
    attest_with_set(address, report).await
}

async fn attest_with_set(address: SocketAddr, mut report: Value) -> String {
    report["attestation"]["rule_sets"] = json!([{
        "source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0",
        "execution_points": ["check"]
    }]);
    let (status, body) = post_json(address, "/v1/attestations", report).await;
    assert_eq!(status, 201, "{body}");
    body["id"].as_str().expect("the id").to_string()
}

async fn read_path(address: SocketAddr, path: String) -> Value {
    let (status, body) = tokio::task::spawn_blocking(move || get(address, &path))
        .await
        .expect("the request finishes");
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).expect("a JSON body")
}

/// The compliance of the set without the `first_seen_at` of each entry, which is a time.
async fn compliance(address: SocketAddr) -> Value {
    let mut entries = read_json(address, COMPLIANCE).await;
    for entry in entries.as_array_mut().expect("entries") {
        let first_seen_at = entry
            .as_object_mut()
            .expect("an entry")
            .remove("first_seen_at");
        assert!(first_seen_at.is_some_and(|time| time.is_string()));
    }
    entries
}

fn unregistered_pass(index: usize, rule: &Value) -> Value {
    check_result(index, "PASS", rule, &check_digest(rule))
}

async fn register_rule(address: SocketAddr, rule: &Value) {
    let rule = json!({"source": rule["source"], "path": rule["path"], "id": rule["id"],
                      "version": rule["version"], "kind": "check", "definition": {}, "files": {}});
    let (status, receipt) = post_json(
        address,
        "/v1/rule-registrations",
        json!({"sender": "ci", "commit": COMMIT, "rules": [rule]}),
    )
    .await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["outcome"], "created", "{receipt}");
}

fn unverified(index: usize, reason: &str) -> Value {
    let rule = rule(index);
    json!({"source": rule["source"], "path": rule["path"], "id": rule["id"],
           "version": "1.0", "status": "PASS", "verification": reason})
}

async fn kept_rows(pool: &PgPool) -> Vec<Value> {
    sqlx::query_scalar(
        "select to_jsonb(c) - 'repository_id' || jsonb_build_object('repository', r.name)
         from repository_current_rule_set_completeness c
         join repositories r on r.id = c.repository_id
         order by r.name, rule_set_id, version",
    )
    .fetch_all(pool)
    .await
    .expect("read the kept completeness")
}

fn entry(repository: &str, registered: bool, complete: bool, members: &Value) -> Value {
    json!({"repository": repository, "version": "1.0", "registered": registered,
           "complete": complete, "non_passing_members": members})
}

// @verifies REQ-0107: a Rule Set registered after the attestation that binds it changes the kept rows from unregistered to its completeness, and a conflicting registration changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn registering_a_set_completes_the_rows_that_bound_it_unregistered() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 2).await;
    attest(address, "github.com/o/passing", &checks, &["PASS", "PASS"]).await;
    attest(address, "github.com/o/failing", &checks, &["PASS", "FAIL"]).await;
    let unregistered = |repository| entry(repository, false, false, &json!([]));
    assert_eq!(
        compliance(address).await,
        json!([
            unregistered("github.com/o/failing"),
            unregistered("github.com/o/passing")
        ])
    );
    assert_eq!(read_json(address, COMPLETED).await, json!([]));

    let (status, receipt) = register_set(address, &checks, "Baseline").await;
    assert_eq!(status, 200, "{receipt}");

    let failure = json!({"source": checks[1].rule()["source"], "path": checks[1].rule()["path"],
                         "id": checks[1].rule()["id"], "version": "1.0", "status": "FAIL"});
    assert_eq!(
        compliance(address).await,
        json!([
            entry("github.com/o/failing", true, false, &json!([failure])),
            entry("github.com/o/passing", true, true, &json!([]))
        ])
    );
    assert_eq!(
        read_json(address, COMPLETED).await,
        json!([{"repository": "github.com/o/passing", "sets": [
            {"source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0", "name": "Baseline"}
        ]}])
    );

    sqlx::query("update repository_current_rule_set_completeness set registered = false, complete = false, non_passing_members = '[]'")
        .execute(&pool)
        .await
        .expect("make the rows stale");
    let (status, receipt) = register_set(address, &checks, "Another name").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["outcome"], "conflict", "{receipt}");
    assert!(
        kept_rows(&pool)
            .await
            .iter()
            .all(|row| row["registered"] == false)
    );
}

// @verifies REQ-0107, REQ-0040: an attestation that is not the newest check attestation of its repository leaves the kept rows as they are, whatever the order in which they arrive, and dates since when the repository uses the version when it is the oldest.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_attestation_arriving_later_does_not_replace_the_kept_rows() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 2).await;
    register_set(address, &checks, "Baseline").await;
    let repository = "github.com/o/name";
    let newer = Utc::now().trunc_subsecs(6) - TimeDelta::hours(2);
    let older = newer - TimeDelta::hours(1);

    let newest = attest_received_at(address, newer, repository, &checks, &["PASS", "PASS"]).await;
    attest_received_at(address, older, repository, &checks, &["PASS", "FAIL"]).await;

    assert_eq!(
        compliance(address).await,
        json!([entry(repository, true, true, &json!([]))])
    );
    let rows = kept_rows(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["attestation_id"], newest);

    let failing = attest_received_at(
        address,
        newer + TimeDelta::hours(1),
        repository,
        &checks,
        &["FAIL", "PASS"],
    )
    .await;
    let rows = kept_rows(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        read_json(address, COMPLIANCE).await[0]["first_seen_at"],
        older.to_rfc3339_opts(SecondsFormat::Micros, true),
        "the version is dated by the oldest attestation that binds it"
    );
    assert_eq!(rows[0]["attestation_id"], failing);
    assert_eq!(rows[0]["complete"], false);
    assert_eq!(rows[0]["non_passing_members"][0]["status"], "FAIL");
    assert_eq!(read_json(address, COMPLETED).await, json!([]));
}

// @verifies REQ-0107: a repository identity longer than 256 characters, up to the gateway's bound of 2,048, is kept with its completeness.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_repository_name_is_kept_in_the_completeness() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 1).await;
    let repository = format!("github.com/o/{}", "n".repeat(2048 - 13));
    register_set(address, &checks, "Baseline").await;
    attest(address, &repository, &checks, &["PASS"]).await;

    let kept = kept_rows(&pool).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["repository"], repository.as_str());
    assert_eq!(kept[0]["complete"], true);
}

// @verifies REQ-0040, REQ-0041, REQ-0107: only a verified PASS satisfies a member; an unregistered
// and a mismatching PASS leave the set incomplete and are reported with their reason, while the
// attestation read keeps the verification of each result.
#[tokio::test(flavor = "multi_thread")]
async fn an_unverified_pass_leaves_the_set_incomplete_with_its_reason() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 2).await;
    register_set(address, &checks, "Baseline").await;
    let mut unregistered_rule = rule(0);
    unregistered_rule["version"] = json!("1.1");
    let unregistered = unregistered_pass(0, &unregistered_rule);
    let mismatch_digest = format!("v2:sha256:{}", "0".repeat(64));
    let mismatch = check_result(1, "PASS", checks[1].rule(), &mismatch_digest);
    assert_ne!(mismatch["rule"]["digest"], checks[1].member(true)["digest"]);

    attest(address, "github.com/o/verified", &checks, &["PASS", "PASS"]).await;
    let report = attestation_with_results(
        "github.com/o/unverified",
        &["check"],
        COMMIT,
        &[unregistered, mismatch],
    );
    let id = attest_with_set(address, report).await;

    assert_eq!(
        compliance(address).await,
        json!([
            entry(
                "github.com/o/unverified",
                true,
                false,
                &json!([unverified(0, "unregistered"), unverified(1, "mismatch")])
            ),
            entry("github.com/o/verified", true, true, &json!([]))
        ])
    );
    let detail = read_path(address, format!("/v1/attestations/{id}")).await;
    let verifications: Vec<&Value> = detail["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| &result["verification"])
        .collect();
    assert_eq!(
        verifications,
        [
            &json!({"status": "unverified", "reason": "unregistered"}),
            &json!({"status": "unverified", "reason": "mismatch"})
        ]
    );
}

// @verifies REQ-0107: a registration of the rule version that a kept PASS reports verifies it and
// completes the set, and a registration of an unrelated rule changes no row.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_registration_that_verifies_a_pass_completes_the_set() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 1).await;
    register_set(address, &checks, "Baseline").await;
    let mut later = rule(0);
    later["version"] = json!("1.1");
    let result = unregistered_pass(0, &later);
    let report = attestation_with_results("github.com/o/name", &["check"], COMMIT, &[result]);
    attest_with_set(address, report).await;
    let before = kept_rows(&pool).await;
    assert_eq!(before[0]["complete"], false);

    let mut unrelated = rule(7);
    unrelated["version"] = json!("1.1");
    register_rule(address, &unrelated).await;
    assert_eq!(kept_rows(&pool).await, before);

    register_rule(address, &later).await;
    assert_eq!(
        compliance(address).await,
        json!([entry("github.com/o/name", true, true, &json!([]))])
    );
}

// @verifies REQ-0046: the commit evidence of an older commit counts only verified PASS results,
// with the registrations current at the read.
#[tokio::test(flavor = "multi_thread")]
async fn the_evidence_of_an_older_commit_counts_only_verified_passes() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 1).await;
    register_set(address, &checks, "Baseline").await;
    let older = "1111111111111111111111111111111111111111";
    let mut later = rule(0);
    later["version"] = json!("1.1");
    let result = unregistered_pass(0, &later);
    let report = attestation_with_results("github.com/o/name", &["check"], older, &[result]);
    attest_with_set(address, report).await;
    attest(address, "github.com/o/name", &checks, &["PASS"]).await;
    let evidence = || {
        read_path(
            address,
            format!(
                "/v1/repositories/commit-evidence?repository=github.com%2Fo%2Fname&commit={older}"
            ),
        )
    };

    let sets = evidence().await["evidence"]["rule_sets"].clone();
    assert_eq!(sets[0]["complete"], false);
    assert_eq!(
        sets[0]["non_passing_members"],
        json!([unverified(0, "unregistered")])
    );

    register_rule(address, &later).await;
    let sets = evidence().await["evidence"]["rule_sets"].clone();
    assert_eq!(sets[0]["complete"], true);
    assert_eq!(sets[0]["non_passing_members"], json!([]));
}

// @verifies REQ-0168: the backfill recomputes the completeness kept before only verified PASS
// results counted, and runs once.
#[tokio::test(flavor = "multi_thread")]
async fn the_backfill_recomputes_completeness_kept_before_verification_counted() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 1).await;
    register_set(address, &checks, "Baseline").await;
    let mut unregistered_rule = rule(0);
    unregistered_rule["version"] = json!("1.1");
    let result = unregistered_pass(0, &unregistered_rule);
    let report = attestation_with_results("github.com/o/name", &["check"], COMMIT, &[result]);
    attest_with_set(address, report).await;
    let recomputed = kept_rows(&pool).await;
    sqlx::query(
        "update repository_current_rule_set_completeness
         set complete = true, non_passing_members = '[]'",
    )
    .execute(&pool)
    .await
    .expect("keep the rows as before");
    assert_eq!(
        read_json(address, COMPLETED)
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );

    repository_days::close_at(&pool, Utc::now())
        .await
        .expect("close the first day");
    let complete = backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");

    assert!(complete);
    assert_eq!(kept_rows(&pool).await, recomputed);
    assert_eq!(read_json(address, COMPLETED).await, json!([]));
}

// @verifies REQ-0040, REQ-0041, REQ-0046, REQ-0107: a member with file-change triggers is satisfied
// without a result and with NOT_RUN, one without triggers with neither, and FAIL, ERROR, WARN and an
// unverified PASS satisfy no member. The attestation read still states the NOT_RUN.
#[tokio::test(flavor = "multi_thread")]
async fn a_triggered_member_that_did_not_run_satisfies_the_set() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 2).await;
    register_triggered_set(address, &checks).await;
    let not_passed = |index: usize, status: &str| {
        let rule = rule(index);
        json!([{"source": rule["source"], "path": rule["path"], "id": rule["id"],
                "version": "1.0", "status": status}])
    };
    let cases = [
        ("a-pass", Some("PASS"), Some("PASS"), json!([])),
        ("b-no-result", None, Some("PASS"), json!([])),
        ("c-not-run", Some("NOT_RUN"), Some("PASS"), json!([])),
        ("d-fail", Some("FAIL"), Some("PASS"), not_passed(0, "FAIL")),
        (
            "e-error",
            Some("ERROR"),
            Some("PASS"),
            not_passed(0, "ERROR"),
        ),
        ("f-warn", Some("WARN"), Some("PASS"), not_passed(0, "WARN")),
        (
            "g-plain-no-result",
            Some("PASS"),
            None,
            not_passed(1, "NOT_RUN"),
        ),
        (
            "h-plain-not-run",
            Some("NOT_RUN"),
            Some("NOT_RUN"),
            not_passed(1, "NOT_RUN"),
        ),
    ];
    let mut expected = Vec::new();
    let mut not_run = String::new();
    for (name, triggered, plain, members) in &cases {
        let repository = format!("github.com/o/{name}");
        let results: Vec<_> = [triggered, plain]
            .into_iter()
            .enumerate()
            .filter_map(|(index, status)| status.map(|status| checks[index].result(index, status)))
            .collect();
        let report = attestation_with_results(&repository, &["check"], COMMIT, &results);
        let id = attest_with_set(address, report).await;
        if *name == "c-not-run" {
            not_run = id;
        }
        expected.push(entry(&repository, true, members == &json!([]), members));
    }
    let mismatch_digest = format!("v2:sha256:{}", "0".repeat(64));
    let mismatch = check_result(0, "PASS", checks[0].rule(), &mismatch_digest);
    let unverified_run = "github.com/o/i-unverified";
    let results = [mismatch, checks[1].result(1, "PASS")];
    let report = attestation_with_results(unverified_run, &["check"], COMMIT, &results);
    attest_with_set(address, report).await;
    let reason = json!([unverified(0, "mismatch")]);
    expected.push(entry(unverified_run, true, false, &reason));

    assert_eq!(compliance(address).await, json!(expected));
    let completed: Vec<Value> = read_json(address, COMPLETED)
        .await
        .as_array()
        .expect("repositories")
        .iter()
        .map(|entry| entry["repository"].clone())
        .collect();
    assert_eq!(
        completed,
        [
            "github.com/o/a-pass",
            "github.com/o/b-no-result",
            "github.com/o/c-not-run"
        ]
    );
    let evidence = read_path(
        address,
        format!(
            "/v1/repositories/commit-evidence?repository=github.com%2Fo%2Fc-not-run&commit={COMMIT}"
        ),
    )
    .await;
    assert_eq!(evidence["evidence"]["rule_sets"][0]["complete"], true);
    let run = read_path(address, format!("/v1/attestations/{not_run}")).await;
    assert_eq!(run["not_run_count"], 1);
    assert_eq!(run["results"][0]["status"], "NOT_RUN");
}

/// Binds a policy of the owner `o` that requires the set of every repository.
async fn require_set(pool: &PgPool) {
    sqlx::query(
        "insert into policy_states
             (source, path, ref, version, commit_sha, document, digest, sender, became_current,
              repository_id)
         values ('github.com/o/policies', '.', 'refs/heads/main', '1.0', $1, $2,
                 'v2:sha256:' || md5('policy'), 'cockpit', true,
                 identify_repository('github.com/o/policies'))",
    )
    .bind(COMMIT)
    .bind(json!({
        "kind": "please-behave/policy", "format": 2, "version": "1.0", "waivers": [],
        "classes": {"everyone": {"type": "all"}},
        "assignments": [{
            "rule_set": {"source": SET_SOURCE, "path": ".", "id": "baseline"},
            "classes": ["everyone"],
            "stages": [{"date": "2026-01-01", "minimum_version": "1.0"}]
        }]
    }))
    .execute(pool)
    .await
    .expect("register the policy");
    normalize_policy_states(pool).await.expect("normalize");
    sqlx::query(
        "insert into policy_binding_events
             (platform, host, owner, source, path, ref, event, actor_id, actor_name,
              repository_id)
         values ('github', 'github.com', 'o', 'github.com/o/policies', '.', 'refs/heads/main',
                 'bound', 5, 'Ada', identify_repository('github.com/o/policies'))",
    )
    .execute(pool)
    .await
    .expect("bind the policy");
}

/// The recorded outcomes of the required set, oldest first, with their start.
async fn outcomes(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "select outcome, valid_from::text from repository_state_intervals
         where dimension = 'rule_set' order by valid_from, id",
    )
    .fetch_all(pool)
    .await
    .expect("read the outcomes")
}

/// Registers the set with the first check disabled and the others enabled.
async fn register_partly_disabled_set(address: SocketAddr, checks: &[RegisteredCheck]) {
    let members = checks
        .iter()
        .enumerate()
        .map(|(index, check)| check.member(index != 0))
        .collect();
    let (status, receipt) = register_members(address, members, "Baseline").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["outcomes"][0]["outcome"], "created", "{receipt}");
}

// @verifies REQ-0040, REQ-0041, REQ-0046, REQ-0107, REQ-0108: a disabled member counts nowhere,
// without a result and with any result, while an enabled one of the same set still decides.
#[tokio::test(flavor = "multi_thread")]
async fn a_disabled_member_counts_nowhere() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 2).await;
    register_partly_disabled_set(address, &checks).await;
    require_set(&pool).await;
    let mismatch_digest = format!("v2:sha256:{}", "0".repeat(64));
    let mismatch = check_result(0, "PASS", checks[0].rule(), &mismatch_digest);
    let failed = |index: usize| {
        let rule = rule(index);
        json!([{"source": rule["source"], "path": rule["path"], "id": rule["id"],
                "version": "1.0", "status": "FAIL"}])
    };
    let cases = [
        ("a-no-result", None, "PASS", json!([])),
        (
            "b-not-run",
            Some(checks[0].result(0, "NOT_RUN")),
            "PASS",
            json!([]),
        ),
        (
            "c-fail",
            Some(checks[0].result(0, "FAIL")),
            "PASS",
            json!([]),
        ),
        ("d-unverified", Some(mismatch), "PASS", json!([])),
        (
            "e-enabled-fails",
            Some(checks[0].result(0, "FAIL")),
            "FAIL",
            failed(1),
        ),
    ];
    let mut expected = Vec::new();
    for (name, disabled, enabled, members) in cases {
        let repository = format!("github.com/o/{name}");
        let results: Vec<_> = disabled
            .into_iter()
            .chain([checks[1].result(1, enabled)])
            .collect();
        let report = attestation_with_results(&repository, &["check"], COMMIT, &results);
        attest_with_set(address, report).await;
        let complete = members == json!([]);
        let evidence = read_path(
            address,
            format!(
                "/v1/repositories/commit-evidence?repository={}&commit={COMMIT}",
                repository.replace('/', "%2F")
            ),
        )
        .await;
        let judged = &evidence["evidence"]["rule_sets"][0];
        assert_eq!(judged["complete"], complete, "{evidence}");
        assert_eq!(judged["non_passing_members"], members, "{evidence}");
        let policy = read_path(
            address,
            format!(
                "/v1/repositories/policy?repository={}",
                repository.replace('/', "%2F")
            ),
        )
        .await;
        let outcome = if complete { "met" } else { "failing" };
        assert_eq!(policy["sets"][0]["outcome"], outcome, "{policy}");
        expected.push(entry(&repository, true, complete, &members));
    }

    assert_eq!(compliance(address).await, json!(expected));
    let completed = read_json(address, COMPLETED).await;
    assert_eq!(completed.as_array().map(Vec::len), Some(4), "{completed}");
}

// @verifies REQ-0040: a set whose members are all disabled is complete for a run that bound it.
#[tokio::test(flavor = "multi_thread")]
async fn a_set_without_an_enabled_member_is_complete_once_bound() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 1).await;
    register_partly_disabled_set(address, &checks).await;
    let repository = "github.com/o/name";

    attest(address, repository, &[], &[]).await;

    assert_eq!(
        compliance(address).await,
        json!([entry(repository, true, true, &json!([]))])
    );
}

// @verifies REQ-0168: on a database that completed the backfill of an earlier release, the backfill
// recomputes the completeness kept before a disabled member stopped counting, with the policy
// outcome, and leaves the outcome recorded before as it was.
#[tokio::test(flavor = "multi_thread")]
async fn the_backfill_completes_sets_kept_as_failing_for_a_disabled_member() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let checks = seed_rules(&pool, 2).await;
    register_partly_disabled_set(address, &checks).await;
    attest(address, "github.com/o/name", &checks[1..], &["PASS"]).await;
    let recomputed = kept_rows(&pool).await;
    assert_eq!(recomputed[0]["complete"], true);
    sqlx::query(
        "update repository_current_rule_set_completeness
         set complete = false, non_passing_members = '[{\"status\": \"NOT_RUN\"}]'",
    )
    .execute(&pool)
    .await
    .expect("keep the row as before");
    sqlx::query(
        "insert into backfills (name, completed_at) values ('triggered-rule-set-completeness', now())",
    )
    .execute(&pool)
    .await
    .expect("record the backfill of the earlier release");
    require_set(&pool).await;
    keep_policy_requirements(&pool)
        .await
        .expect("keep the requirements");
    let before = outcomes(&pool).await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].0, "failing");

    backfill::run_pending(&pool, &OverviewConfig::default())
        .await
        .expect("backfill");

    assert_eq!(kept_rows(&pool).await, recomputed);
    let after = outcomes(&pool).await;
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[1].0, "met");
    let policy = read_json(
        address,
        "/v1/repositories/policy?repository=github.com%2Fo%2Fname",
    )
    .await;
    assert_eq!(policy["sets"][0]["outcome"], "met", "{policy}");
}
