mod support {
    pub mod envelope;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
    pub mod registered_rules;
}

use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::envelope::attestation_envelope as envelope;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::migrated_pool;
use support::platform_sync::{access as access_with, inventory_entry, post_sync, sync_now, user};
use support::postgres::postgres;
use support::registered_rules::{check_digest, seed_v2_check};
use tokio::net::TcpListener;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const SET_SOURCE: &str = "github.com/example/sets";
const OPEN: &str = "github.com/owner/open";
const SHARED: &str = "github.com/owner/shared";
const HIDDEN: &str = "github.com/owner/hidden";
const STALE: &str = "github.com/owner/stale";
const UNKNOWN: &str = "github.com/owner/unlisted";
const REPOSITORIES: [&str; 4] = [OPEN, SHARED, HIDDEN, STALE];

// The member of the shared repository, the administrator of the hidden one and a collaborator
// of the public repository only.
const MEMBER: i64 = 7;
const OWNER: i64 = 8;
const FOREIGN: i64 = 9;
// An administrator of the public repository only.
const PUBLIC_ADMIN: i64 = 10;

async fn start_service(pool: PgPool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(http::run(listener, pool));
    address
}

async fn read_as(address: SocketAddr, viewer: i64, path: String) -> (u16, Value) {
    let (status, body) = tokio::task::spawn_blocking(move || {
        get_as(address, &path, &[("X-Viewer-Id", &viewer.to_string())])
    })
    .await
    .expect("the request finishes");
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn post_ok(address: SocketAddr, path: &'static str, body: Value, status: u16) {
    let (actual, receipt) =
        tokio::task::spawn_blocking(move || post(address, path, &body.to_string()))
            .await
            .expect("the request finishes");
    assert_eq!(actual, status, "{receipt}");
}

fn encoded(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'-' | b'.' | b'_' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn access(coverage: &str, read_at: chrono::DateTime<chrono::Utc>, users: &[i64]) -> Value {
    let users: Vec<Value> = users
        .iter()
        .map(|id| {
            let administrator = ![MEMBER, FOREIGN].contains(id);
            user(
                *id,
                if administrator { "admin" } else { "pull" },
                administrator,
            )
        })
        .collect();
    access_with(coverage, read_at, &users)
}

async fn seed(address: SocketAddr) {
    let now = sync_now();
    let stale = now - chrono::TimeDelta::days(3);
    let inventory: Vec<Value> = [
        (
            "open",
            true,
            access("all", now, &[OWNER, PUBLIC_ADMIN, FOREIGN]),
        ),
        ("shared", false, access("all", now, &[MEMBER, OWNER])),
        ("hidden", false, access("all", now, &[OWNER])),
        ("stale", false, access("all", stale, &[MEMBER, OWNER])),
    ]
    .into_iter()
    .map(|(name, public, access)| {
        let mut entry = inventory_entry(name, false, &access);
        entry["public"] = json!(public);
        entry
    })
    .collect();
    post_sync(address, "owner/*", now, &inventory, &[]).await;
    post_ok(
        address,
        "/v1/target-registrations",
        json!({"sender": "ci", "targets": [{"name": "production"}]}),
        200,
    )
    .await;
}

fn rule() -> Value {
    json!({
        "source": "github.com/example/rules", "path": ".please/checks", "id": "member",
        "version": "1.0", "kind": "check"
    })
}

async fn register_set(address: SocketAddr, pool: &PgPool) {
    let digest = seed_v2_check(pool, &rule(), COMMIT).await;
    let sets = ["baseline", "private"].map(|id| {
        json!({
            "source": SET_SOURCE, "path": ".", "id": id, "version": "1.0",
            "definition": {}, "members": [{
                "source": rule()["source"], "path": rule()["path"], "id": "member",
                "version": "1.0", "digest": digest, "enabled": true
            }]
        })
    });
    post_ok(
        address,
        "/v1/rule-set-registrations",
        json!({"sender": "ci", "commit": COMMIT, "sets": sets}),
        200,
    )
    .await;
}

async fn facts(address: SocketAddr, repository: &str) {
    let mut report = envelope(repository, &["check"], COMMIT, &["PASS"]);
    report["attestation"]["rule_sets"] = json!([{
        "source": SET_SOURCE, "path": ".", "id": "baseline", "version": "1.0",
        "execution_points": ["check"]
    }]);
    report["attestation"]["results"][0]["rule"] = json!({
        "source": rule()["source"], "path": rule()["path"], "id": "member",
        "version": "1.0", "digest": check_digest(&rule())
    });
    post_ok(address, "/v1/attestations", report, 201).await;
    post_ok(
        address,
        "/v1/facts/releases",
        json!({
            "repository": repository, "version": "v1", "commit": COMMIT,
            "sender": "release-ci", "auth_method": "api_key"
        }),
        201,
    )
    .await;
    post_ok(
        address,
        "/v1/facts/deployments",
        json!({
            "target": "production", "repository": repository, "version": "v1",
            "sender": "ci", "auth_method": "api_key"
        }),
        201,
    )
    .await;
}

// The newest check of the hidden repository binds only the set no visible repository uses.
async fn bind_private_set(address: SocketAddr) {
    let mut report = envelope(HIDDEN, &["check"], COMMIT, &["PASS"]);
    report["attestation"]["rule_sets"] = json!([{
        "source": SET_SOURCE, "path": ".", "id": "private", "version": "1.0",
        "execution_points": ["check"]
    }]);
    report["attestation"]["results"][0]["rule"] = json!({
        "source": rule()["source"], "path": rule()["path"], "id": "member",
        "version": "1.0", "digest": check_digest(&rule())
    });
    post_ok(address, "/v1/attestations", report, 201).await;
}

async fn scoped_service() -> (SocketAddr, impl Sized) {
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    seed(address).await;
    register_set(address, &pool).await;
    for repository in REPOSITORIES.into_iter().chain([UNKNOWN]) {
        facts(address, repository).await;
    }
    (address, postgres)
}

fn repositories(entries: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = entries
        .as_array()
        .expect("an array")
        .iter()
        .map(|entry| entry["repository"].as_str().expect("a repository"))
        .collect();
    names.sort_unstable();
    names
}

async fn paged(address: SocketAddr, viewer: i64, path: &str) -> Vec<Value> {
    let mut all = Vec::new();
    let mut next = format!("{path}?limit=1");
    loop {
        let (status, page) = read_as(address, viewer, next.clone()).await;
        assert_eq!(status, 200, "{next}");
        let page = page.as_array().expect("an array").clone();
        let Some(last) = page.last() else {
            return all;
        };
        next = if path.contains("deployments") {
            format!("{path}?limit=1&before={}", last["id"].as_str().unwrap())
        } else {
            let cursor = json!({"repository": last["repository"], "version": last["version"]});
            format!("{path}?limit=1&before={}", encoded(&cursor.to_string()))
        };
        all.extend(page);
    }
}

// @verifies REQ-0080: the repository overview covers only repositories the viewer can see.
#[tokio::test(flavor = "multi_thread")]
async fn overview_lists_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    for (viewer, expected) in [
        (FOREIGN, vec![OPEN]),
        (MEMBER, vec![OPEN, SHARED]),
        (OWNER, vec![HIDDEN, OPEN, SHARED]),
    ] {
        let (status, overview) = read_as(address, viewer, "/v1/repositories/overview".into()).await;
        assert_eq!(status, 200);
        assert_eq!(
            repositories(&overview["repositories"]),
            expected,
            "viewer {viewer}"
        );
    }
}

// @verifies REQ-0080: completed Rule Sets cover only repositories the viewer can see.
#[tokio::test(flavor = "multi_thread")]
async fn completed_rule_sets_cover_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    for (viewer, expected) in [
        (FOREIGN, vec![OPEN]),
        (MEMBER, vec![OPEN, SHARED]),
        (OWNER, vec![HIDDEN, OPEN, SHARED]),
    ] {
        let (status, sets) = read_as(
            address,
            viewer,
            "/v1/repositories/completed-rule-sets".into(),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(repositories(&sets), expected, "viewer {viewer}");
    }
}

// @verifies REQ-0080: Rule Set compliance lists only repositories the viewer can see.
#[tokio::test(flavor = "multi_thread")]
async fn rule_set_compliance_covers_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    bind_private_set(address).await;
    let identity = |id: &str| {
        format!(
            "/v1/rule-sets/compliance?source={}&path=.&id={id}",
            encoded(SET_SOURCE)
        )
    };
    for (viewer, baseline, private) in [
        (FOREIGN, vec![OPEN], vec![]),
        (MEMBER, vec![OPEN, SHARED], vec![]),
        (OWNER, vec![OPEN, SHARED], vec![HIDDEN]),
    ] {
        for (id, expected) in [("baseline", baseline), ("private", private)] {
            let (status, entries) = read_as(address, viewer, identity(id)).await;
            assert_eq!(status, 200);
            assert_eq!(repositories(&entries), expected, "viewer {viewer} {id}");
        }
    }
}

// @verifies REQ-0080: a Rule Set used only in repositories the viewer cannot see is listed as
// unused, and its definition stays visible.
#[tokio::test(flavor = "multi_thread")]
async fn rule_set_usage_counts_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    bind_private_set(address).await;
    for (viewer, archived) in [(FOREIGN, true), (MEMBER, true), (OWNER, false)] {
        let (status, sets) = read_as(
            address,
            viewer,
            "/v1/rule-sets?include_archived=true".into(),
        )
        .await;
        assert_eq!(status, 200);
        let state: Vec<(&str, bool)> = sets
            .as_array()
            .expect("an array")
            .iter()
            .map(|set| {
                (
                    set["id"].as_str().unwrap(),
                    set["archived"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            state,
            vec![("baseline", false), ("private", archived)],
            "viewer {viewer}"
        );
        let (status, versions) = read_as(
            address,
            viewer,
            format!(
                "/v1/rule-sets/detail?source={}&path=.&id=private",
                encoded(SET_SOURCE)
            ),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(versions.as_array().expect("an array").len(), 1);
    }
}

// @verifies REQ-0080: release lists, their paging and their filters cover only visible
// repositories, and a repository the viewer cannot see reads as one without releases.
#[tokio::test(flavor = "multi_thread")]
async fn release_lists_cover_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    for (viewer, expected) in [
        (FOREIGN, vec![OPEN]),
        (MEMBER, vec![OPEN, SHARED]),
        (OWNER, vec![HIDDEN, OPEN, SHARED]),
    ] {
        let (status, latest) = read_as(address, viewer, "/v1/releases/latest".into()).await;
        assert_eq!(status, 200);
        assert_eq!(repositories(&latest), expected, "viewer {viewer}");
        let pages = paged(address, viewer, "/v1/releases/latest").await;
        assert_eq!(repositories(&json!(pages)), expected, "viewer {viewer}");
    }
    for repository in [HIDDEN, SHARED, STALE, UNKNOWN] {
        let named = format!("repository={}", encoded(repository));
        let (status, history) = read_as(address, FOREIGN, format!("/v1/releases?{named}")).await;
        assert_eq!((status, history), (200, json!([])), "{repository}");
        let (status, latest) =
            read_as(address, FOREIGN, format!("/v1/releases/latest?{named}")).await;
        assert_eq!((status, latest), (200, json!([])), "{repository}");
    }
    let (status, history) = read_as(
        address,
        FOREIGN,
        format!("/v1/releases?repository={}", encoded(OPEN)),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(repositories(&history), [OPEN]);
}

// @verifies REQ-0080: a cursor naming a repository the viewer cannot see is rejected like an
// unknown one.
#[tokio::test(flavor = "multi_thread")]
async fn release_cursors_of_invisible_repositories_are_rejected() {
    let (address, _postgres) = scoped_service().await;
    for repository in [HIDDEN, UNKNOWN] {
        let cursor = json!({"repository": repository, "version": "v1"}).to_string();
        let (status, _) = read_as(
            address,
            FOREIGN,
            format!("/v1/releases/latest?before={}", encoded(&cursor)),
        )
        .await;
        assert_eq!(status, 400, "{repository}");
    }
}

// @verifies REQ-0080: release detail answers not found for an invisible repository, as for a
// missing one, including guessed identifiers.
#[tokio::test(flavor = "multi_thread")]
async fn release_detail_hides_invisible_repositories() {
    let (address, _postgres) = scoped_service().await;
    let detail = |repository: &str| {
        format!(
            "/v1/releases/detail?repository={}&version=v1",
            encoded(repository)
        )
    };
    let (status, release) = read_as(address, FOREIGN, detail(OPEN)).await;
    assert_eq!(status, 200);
    assert_eq!(release["repository"], OPEN);
    let missing = read_as(address, FOREIGN, detail("github.com/owner/none")).await;
    assert_eq!(missing.0, 404);
    for repository in [HIDDEN, SHARED, STALE, UNKNOWN] {
        assert_eq!(
            read_as(address, FOREIGN, detail(repository)).await,
            missing,
            "{repository}"
        );
    }
    assert_eq!(read_as(address, MEMBER, detail(SHARED)).await.0, 200);
    assert_eq!(read_as(address, MEMBER, detail(HIDDEN)).await, missing);
    assert_eq!(read_as(address, MEMBER, detail(STALE)).await, missing);
    assert_eq!(read_as(address, OWNER, detail(HIDDEN)).await.0, 200);
}

// @verifies REQ-0080: deployments, their paging and their filter cover only visible repositories.
#[tokio::test(flavor = "multi_thread")]
async fn deployments_cover_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    for (viewer, expected) in [
        (FOREIGN, vec![OPEN]),
        (MEMBER, vec![OPEN, SHARED]),
        (OWNER, vec![HIDDEN, OPEN, SHARED]),
    ] {
        let (status, list) = read_as(address, viewer, "/v1/deployments".into()).await;
        assert_eq!(status, 200);
        assert_eq!(repositories(&list), expected, "viewer {viewer}");
        let pages = paged(address, viewer, "/v1/deployments").await;
        assert_eq!(repositories(&json!(pages)), expected, "viewer {viewer}");
    }
    for repository in [HIDDEN, STALE, UNKNOWN] {
        let (status, list) = read_as(
            address,
            FOREIGN,
            format!("/v1/deployments?repository={}", encoded(repository)),
        )
        .await;
        assert_eq!((status, list), (200, json!([])), "{repository}");
    }

    let (_, all) = read_as(address, OWNER, "/v1/deployments".into()).await;
    let hidden_id = all
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["repository"] == HIDDEN)
        .expect("a deployment of the hidden repository")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for query in [
        format!("before={hidden_id}"),
        format!("repository={}&before={hidden_id}", encoded(HIDDEN)),
    ] {
        let (status, _) = read_as(address, FOREIGN, format!("/v1/deployments?{query}")).await;
        assert_eq!(status, 400, "{query}");
    }
}

// @verifies REQ-0080, REQ-0120: the monitoring history and its cursor cover only visible repositories.
#[tokio::test(flavor = "multi_thread")]
async fn monitoring_history_covers_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    for repository in [SHARED, HIDDEN] {
        let request = json!({
            "sender": "cockpit", "repository": repository, "actor": OWNER.to_string(),
            "actor_name": "Owner", "mode": "ignored", "note": "Not governed here"
        });
        post_ok(address, "/v1/repositories/monitoring", request, 204).await;
    }
    let history = |repository: &str| {
        format!(
            "/v1/repositories/monitoring-history?repository={}",
            encoded(repository)
        )
    };
    for (viewer, repository, events) in [
        (MEMBER, SHARED, 1),
        (OWNER, SHARED, 1),
        (OWNER, HIDDEN, 1),
        (FOREIGN, SHARED, 0),
        (FOREIGN, HIDDEN, 0),
        (MEMBER, HIDDEN, 0),
        (MEMBER, STALE, 0),
        (OWNER, UNKNOWN, 0),
    ] {
        let (status, page) = read_as(address, viewer, history(repository)).await;
        assert_eq!(status, 200, "viewer {viewer} {repository}");
        assert_eq!(
            page.as_array().map(Vec::len),
            Some(events),
            "viewer {viewer} {repository}"
        );
    }
    let (_, page) = read_as(address, OWNER, history(HIDDEN)).await;
    let id = page[0]["id"].as_str().unwrap().to_owned();
    let (status, _) = read_as(address, FOREIGN, format!("{}&before={id}", history(HIDDEN))).await;
    assert_eq!(status, 400);
    let (status, _) = read_as(address, OWNER, format!("{}&before={id}", history(SHARED))).await;
    assert_eq!(status, 400);
}

// @verifies REQ-0080, REQ-0119: commit detail, commit evidence and the push records of a commit
// of an invisible repository read as those of an unknown one.
#[tokio::test(flavor = "multi_thread")]
async fn commit_reads_hide_invisible_repositories() {
    let (address, _postgres) = scoped_service().await;
    for repository in REPOSITORIES.into_iter().chain([UNKNOWN]) {
        let record = json!({
            "repository": repository, "sender": "ci", "truncated": false,
            "ref_updates": [{"ref": "refs/heads/main", "old": null, "new": COMMIT}],
            "commits": [{"commit": COMMIT, "run_ids": []}]
        })
        .to_string();
        let response = tokio::task::spawn_blocking(move || post(address, "/v1/pushes", &record))
            .await
            .expect("the request finishes");
        assert_eq!(response, (201, String::new()));
    }
    let query = |repository: &str| format!("repository={}&commit={COMMIT}", encoded(repository));
    let pushes = |repository: &str| format!("/v1/commits/pushes?{}", query(repository));
    let (status, visible) = read_as(address, FOREIGN, pushes(OPEN)).await;
    assert_eq!((status, visible.as_array().map(Vec::len)), (200, Some(1)));
    for repository in [HIDDEN, SHARED, STALE, UNKNOWN] {
        assert_eq!(
            read_as(address, FOREIGN, pushes(repository)).await,
            (200, json!([])),
            "{repository}"
        );
    }
    assert_eq!(
        read_as(address, MEMBER, pushes(SHARED))
            .await
            .1
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let detail = |repository: &str| format!("/v1/commits/detail?{}", query(repository));
    let evidence =
        |repository: &str| format!("/v1/repositories/commit-evidence?{}", query(repository));
    let (status, visible) = read_as(address, FOREIGN, detail(OPEN)).await;
    assert_eq!((status, visible.as_array().map(Vec::len)), (200, Some(1)));
    let (status, visible) = read_as(address, FOREIGN, evidence(OPEN)).await;
    assert_eq!(status, 200);
    assert!(visible["evidence"].is_object());
    for repository in [HIDDEN, SHARED, STALE, UNKNOWN] {
        assert_eq!(
            read_as(address, FOREIGN, detail(repository)).await,
            (200, json!([])),
            "{repository}"
        );
        assert_eq!(
            read_as(address, FOREIGN, evidence(repository)).await,
            (200, json!({"evidence": null})),
            "{repository}"
        );
    }
    assert_eq!(
        read_as(address, MEMBER, detail(SHARED))
            .await
            .1
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        read_as(address, MEMBER, evidence(HIDDEN)).await,
        (200, json!({"evidence": null}))
    );
}

async fn stored_ids(address: SocketAddr) -> Vec<(&'static str, String)> {
    let mut ids = Vec::new();
    for repository in REPOSITORIES.into_iter().chain([UNKNOWN]) {
        let report = envelope(repository, &["check"], COMMIT, &["PASS"]);
        let (status, receipt) = tokio::task::spawn_blocking(move || {
            post(address, "/v1/attestations", &report.to_string())
        })
        .await
        .expect("the request finishes");
        assert_eq!(status, 201, "{receipt}");
        let receipt: Value = serde_json::from_str(&receipt).expect("a JSON receipt");
        ids.push((
            repository,
            receipt["id"].as_str().expect("an id").to_owned(),
        ));
    }
    ids
}

// @verifies REQ-0080: the latest attestations cover only repositories the viewer can see.
#[tokio::test(flavor = "multi_thread")]
async fn latest_attestations_cover_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    for (viewer, expected) in [
        (FOREIGN, vec![OPEN]),
        (MEMBER, vec![OPEN, SHARED]),
        (OWNER, vec![HIDDEN, OPEN, SHARED]),
    ] {
        let (status, latest) = read_as(address, viewer, "/v1/attestations/latest".into()).await;
        assert_eq!(status, 200);
        assert_eq!(repositories(&latest), expected, "viewer {viewer}");
    }
}

// @verifies REQ-0080: the attestation history, its paging, its repository filter and a guessed
// cursor reveal nothing of repositories the viewer cannot see.
#[tokio::test(flavor = "multi_thread")]
async fn attestation_history_covers_only_visible_repositories() {
    let (address, _postgres) = scoped_service().await;
    stored_ids(address).await;
    for (viewer, expected) in [
        (FOREIGN, vec![OPEN, OPEN]),
        (MEMBER, vec![OPEN, OPEN, SHARED, SHARED]),
        (OWNER, vec![HIDDEN, HIDDEN, OPEN, OPEN, SHARED, SHARED]),
    ] {
        let (status, history) = read_as(address, viewer, "/v1/attestations".into()).await;
        assert_eq!(status, 200);
        assert_eq!(repositories(&history), expected, "viewer {viewer}");

        let mut pages = Vec::new();
        let mut path = "/v1/attestations?limit=1".to_owned();
        loop {
            let (status, page) = read_as(address, viewer, path).await;
            assert_eq!(status, 200);
            let page = page.as_array().expect("an array").clone();
            let Some(last) = page.last() else { break };
            path = format!(
                "/v1/attestations?limit=1&before={}",
                last["id"].as_str().unwrap()
            );
            pages.extend(page);
        }
        assert_eq!(repositories(&json!(pages)), expected, "viewer {viewer}");
    }
    for repository in [HIDDEN, SHARED, STALE, UNKNOWN] {
        let (status, history) = read_as(
            address,
            FOREIGN,
            format!("/v1/attestations?repository={}", encoded(repository)),
        )
        .await;
        assert_eq!((status, history), (200, json!([])), "{repository}");
    }
    let (_, newest) = read_as(address, OWNER, "/v1/attestations?limit=1".into()).await;
    let cursor = newest[0]["id"].as_str().unwrap();
    let (_, foreign) = read_as(
        address,
        FOREIGN,
        format!("/v1/attestations?before={cursor}"),
    )
    .await;
    assert_eq!(repositories(&foreign), [OPEN, OPEN]);
}

// @verifies REQ-0080: the attestation detail answers as for a missing attestation when the
// repository is invisible, including a guessed identifier.
#[tokio::test(flavor = "multi_thread")]
async fn attestation_detail_hides_invisible_repositories() {
    let (address, _postgres) = scoped_service().await;
    let ids = stored_ids(address).await;
    let detail = |id: &str| format!("/v1/attestations/{id}");
    let missing = read_as(
        address,
        FOREIGN,
        detail("0192f0a0-0000-7000-8000-000000000001"),
    )
    .await;
    assert_eq!(missing.0, 404);
    for (repository, id) in &ids {
        let seen = read_as(address, FOREIGN, detail(id)).await;
        if *repository == OPEN {
            assert_eq!(seen.0, 200);
            assert_eq!(seen.1["repository"], OPEN);
        } else {
            assert_eq!(seen, missing, "{repository}");
        }
    }
    let of = |repository: &str| {
        ids.iter()
            .find(|(name, _)| *name == repository)
            .expect("an attestation")
            .1
            .clone()
    };
    assert_eq!(read_as(address, MEMBER, detail(&of(SHARED))).await.0, 200);
    assert_eq!(read_as(address, MEMBER, detail(&of(HIDDEN))).await, missing);
    assert_eq!(read_as(address, MEMBER, detail(&of(STALE))).await, missing);
    assert_eq!(read_as(address, OWNER, detail(&of(HIDDEN))).await.0, 200);
    assert_eq!(read_as(address, OWNER, detail(&of(UNKNOWN))).await, missing);
}

async fn write_monitoring(
    address: SocketAddr,
    clear: bool,
    repository: &str,
    actor: &str,
) -> (u16, Value) {
    let path = if clear {
        "/v1/repositories/monitoring/clear"
    } else {
        "/v1/repositories/monitoring"
    };
    let mut body = json!({
        "sender": "cockpit", "repository": repository, "actor": actor, "actor_name": "A. Viewer"
    });
    if !clear {
        body["mode"] = json!("lenient");
        body["note"] = json!("Governed elsewhere");
    }
    let (status, response) =
        tokio::task::spawn_blocking(move || post(address, path, &body.to_string()))
            .await
            .expect("the request finishes");
    (
        status,
        serde_json::from_str(&response).unwrap_or(Value::Null),
    )
}

// @verifies REQ-0071: only an administrator with fresh stored access of that repository writes.
#[tokio::test(flavor = "multi_thread")]
async fn monitoring_writes_require_a_repository_administrator() {
    let (address, _postgres) = scoped_service().await;
    for clear in [false, true] {
        let (status, _) = write_monitoring(address, clear, HIDDEN, &OWNER.to_string()).await;
        assert_eq!(status, 204, "administrator, clear {clear}");
        for (repository, viewer, case) in [
            (SHARED, MEMBER, "collaborator without administrator rights"),
            (HIDDEN, MEMBER, "collaborator of another repository"),
            (HIDDEN, FOREIGN, "viewer of the public repository only"),
            (STALE, OWNER, "stale access of an administrator"),
        ] {
            let (status, _) =
                write_monitoring(address, clear, repository, &viewer.to_string()).await;
            assert_eq!(status, 403, "{case}, clear {clear}");
        }
        let missing = "github.com/owner/missing";
        let (status, _) = write_monitoring(address, clear, missing, &OWNER.to_string()).await;
        assert_eq!(status, 404, "unknown repository, clear {clear}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn administrators_write_only_for_their_own_public_repository() {
    let (address, _postgres) = scoped_service().await;
    let owner = OWNER.to_string();
    assert_eq!(write_monitoring(address, false, OPEN, &owner).await.0, 204);
    assert_eq!(
        write_monitoring(address, false, SHARED, &owner).await.0,
        204
    );
    let (_, overview) = read_as(address, FOREIGN, "/v1/repositories/overview".into()).await;
    let open = overview["repositories"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["repository"] == OPEN))
        .expect("the public repository is visible to its collaborators");
    assert_eq!(open["monitoring"], "lenient");
    let public_admin = PUBLIC_ADMIN.to_string();
    assert_eq!(
        write_monitoring(address, false, OPEN, &public_admin)
            .await
            .0,
        204
    );
    assert_eq!(
        write_monitoring(address, false, HIDDEN, &public_admin)
            .await
            .0,
        403
    );
    assert_eq!(
        write_monitoring(address, false, OPEN, &FOREIGN.to_string())
            .await
            .0,
        403
    );
}

// @verifies REQ-0072: an overview entry states whether the viewer administers that repository.
#[tokio::test(flavor = "multi_thread")]
async fn overview_reports_whether_the_viewer_administers() {
    let (address, _postgres) = scoped_service().await;
    for (viewer, administered) in [
        (OWNER, vec![HIDDEN, OPEN, SHARED]),
        (MEMBER, vec![]),
        (FOREIGN, vec![]),
        (PUBLIC_ADMIN, vec![OPEN]),
    ] {
        let (status, overview) = read_as(address, viewer, "/v1/repositories/overview".into()).await;
        assert_eq!(status, 200);
        let entries = overview["repositories"].as_array().expect("entries");
        assert!(
            entries.iter().all(|entry| entry["repository"] != STALE),
            "stale access, viewer {viewer}"
        );
        let mut actual: Vec<&str> = entries
            .iter()
            .filter(|entry| entry["viewer_administers"] == true)
            .filter_map(|entry| entry["repository"].as_str())
            .collect();
        actual.sort_unstable();
        assert_eq!(actual, administered, "viewer {viewer}");
        assert!(
            entries
                .iter()
                .all(|entry| entry["viewer_administers"].is_boolean())
        );
    }
}

// @verifies REQ-0138: an overview entry carries the viewer's stored permission level under the
// age rule of the administrator flag, and the two agree.
#[tokio::test(flavor = "multi_thread")]
async fn overview_reports_the_permission_level_of_the_viewer() {
    const VIEWER: i64 = 21;
    const OTHER: i64 = 22;
    let postgres = postgres().await;
    let address = start_service(migrated_pool(&postgres).await).await;
    let now = sync_now();
    let stale = now - chrono::TimeDelta::days(3);
    let listed = |level: &str| {
        access_with(
            "all",
            now,
            &[
                user(VIEWER, level, level == "admin"),
                user(OTHER, "admin", true),
            ],
        )
    };
    let entry = |name: &str, access: &Value, public: bool| {
        let mut entry = inventory_entry(name, false, access);
        entry["public"] = json!(public);
        entry
    };
    let inventory = [
        entry("pull", &listed("pull"), false),
        entry("triage", &listed("triage"), false),
        entry("push", &listed("push"), false),
        entry("maintain", &listed("maintain"), false),
        entry("admin", &listed("admin"), false),
        entry(
            "none",
            &access_with("all", now, &[user(OTHER, "admin", true)]),
            true,
        ),
        entry(
            "stale",
            &access_with("all", stale, &[user(VIEWER, "push", false)]),
            false,
        ),
        entry("gone", &listed("push"), false),
    ];
    post_sync(address, "owner/*", now, &inventory, &[]).await;
    let remaining: Vec<Value> = inventory
        .iter()
        .filter(|entry| entry["name"] != "gone")
        .cloned()
        .collect();
    post_sync(
        address,
        "owner/*",
        now + chrono::TimeDelta::seconds(1),
        &remaining,
        &[],
    )
    .await;

    let (status, overview) = read_as(address, VIEWER, "/v1/repositories/overview".into()).await;
    assert_eq!(status, 200);
    let levels: Vec<(String, Value)> = overview["repositories"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            let administers = entry["viewer_administers"].as_bool().expect("flag");
            assert_eq!(
                entry["viewer_permission"] == "admin",
                administers,
                "agreement for {}",
                entry["repository"]
            );
            (
                entry["repository"].as_str().expect("key").to_owned(),
                entry["viewer_permission"].clone(),
            )
        })
        .collect();
    assert_eq!(
        levels,
        [
            ("github.com/owner/admin", json!("admin")),
            ("github.com/owner/gone", Value::Null),
            ("github.com/owner/maintain", json!("maintain")),
            ("github.com/owner/none", Value::Null),
            ("github.com/owner/pull", json!("pull")),
            ("github.com/owner/push", json!("push")),
            ("github.com/owner/triage", json!("triage")),
        ]
        .map(|(repository, level)| (repository.to_owned(), level))
    );
}

// @verifies REQ-0140: an overview entry carries the stored ownership file for the repositories
// the viewer can see only, and null when none or none was reported, as a row of the release
// before reads.
#[tokio::test(flavor = "multi_thread")]
async fn overview_reports_the_ownership_file() {
    const VIEWER: i64 = 31;
    let postgres = postgres().await;
    let pool = migrated_pool(&postgres).await;
    let address = start_service(pool.clone()).await;
    let now = sync_now();
    let listed = access_with("all", now, &[user(VIEWER, "push", false)]);
    let unlisted = access_with("all", now, &[user(32, "admin", true)]);
    let entry = |name: &str, access: &Value, path: Option<Value>| {
        let mut entry = inventory_entry(name, false, access);
        if let Some(path) = path {
            entry["ownership_file"] = path;
        }
        entry
    };
    let inventory = [
        entry("docs", &listed, Some(json!("docs/CODEOWNERS"))),
        entry("none", &listed, Some(json!(null))),
        entry("unreported", &listed, None),
        entry("previous", &listed, Some(json!("CODEOWNERS"))),
        entry("hidden", &unlisted, Some(json!(".github/CODEOWNERS"))),
    ];
    post_sync(address, "owner/*", now, &inventory, &[]).await;
    sqlx::query("update repository_inventory set ownership_file = null where name = 'previous'")
        .execute(&pool)
        .await
        .expect("restore the shape of the previous release");

    let (status, overview) = read_as(address, VIEWER, "/v1/repositories/overview".into()).await;
    assert_eq!(status, 200);
    let paths: Vec<(String, Value)> = overview["repositories"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["repository"].as_str().expect("key").to_owned(),
                entry["ownership_file"].clone(),
            )
        })
        .collect();
    assert_eq!(
        paths,
        [
            ("github.com/owner/docs", json!("docs/CODEOWNERS")),
            ("github.com/owner/none", Value::Null),
            ("github.com/owner/previous", Value::Null),
            ("github.com/owner/unreported", Value::Null),
        ]
        .map(|(repository, path)| (repository.to_owned(), path))
    );
}
