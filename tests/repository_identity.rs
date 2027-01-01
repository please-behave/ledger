mod support {
    pub mod envelope;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
    pub mod read_schema;
    pub mod registered_checks;
    pub mod registered_rules;
}

use chrono::{DateTime, TimeDelta, Utc};
use ledger::http;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::fmt::Write as _;
use std::net::SocketAddr;
use support::envelope::attestation_with_results;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{TestDatabase, migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use support::read_schema::read_validator;
use support::registered_checks::{RegisteredCheck, attestation_envelope};
use tokio::net::TcpListener;

/// Lists every repository that a test gives it.
const VIEWER: i64 = 1;
/// Was listed for the earlier repository of a reused name alone.
const FORMER: i64 = 2;
/// Administers the owner `acme` and is listed for no repository.
const ADMINISTRATOR: i64 = 5;
/// Administers another owner of the same host.
const STRANGER: i64 = 6;
const NOTHING: [&str; 0] = [];
const RULES: &str = "github.com/catalog/rules";

struct World {
    address: SocketAddr,
    pool: PgPool,
    check: RegisteredCheck,
    start: DateTime<Utc>,
    _database: TestDatabase,
}

struct Listed {
    name: &'static str,
    number: i64,
    viewer: i64,
}

fn listed(name: &'static str, number: i64, viewer: i64) -> Listed {
    Listed {
        name,
        number,
        viewer,
    }
}

/// The commit of the records that a test reports with one character.
fn commit(mark: char) -> String {
    mark.to_string().repeat(40)
}

/// The version of the release that comes with the records of a character.
fn version(mark: char) -> String {
    format!("9.9.9-{mark}{mark}{mark}")
}

/// The version of the Rule Set that the records of a character bind.
fn set_version(mark: char) -> String {
    format!("77.{}", u32::from(mark))
}

fn encoded(name: &str) -> String {
    format!("github.com%2Facme%2F{name}")
}

impl World {
    async fn start() -> Self {
        let database = migrated_postgres().await;
        let pool = migrated_pool(&database).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        let rule = json!({
            "source": RULES, "path": "checks", "id": "lint", "version": "1.0", "kind": "check"
        });
        let check = RegisteredCheck::seed(&pool, rule, &commit('0')).await;
        let world = Self {
            address,
            pool,
            check,
            start: sync_now() - TimeDelta::minutes(20),
            _database: database,
        };
        let target = json!({ "sender": "ops", "targets": [{ "name": "live" }] });
        assert_eq!(world.post("/v1/target-registrations", target).await, 200);
        let sets: Vec<Value> = ['a', 'b', 'c']
            .map(|mark| {
                json!({
                    "source": RULES, "path": "sets", "id": "base", "version": set_version(mark),
                    "definition": {}, "members": [world.check.member(true)]
                })
            })
            .to_vec();
        let sets = json!({ "sender": "ci", "commit": commit('0'), "sets": sets });
        assert_eq!(world.post("/v1/rule-set-registrations", sets).await, 200);
        world
    }

    async fn post(&self, path: &'static str, body: Value) -> u16 {
        let address = self.address;
        tokio::task::spawn_blocking(move || post(address, path, &body.to_string()).0)
            .await
            .expect("the write finishes")
    }

    async fn sync_owner(
        &self,
        owner: &str,
        administrator: Option<i64>,
        minute: i64,
        found: &[Listed],
    ) {
        let at = self.start + TimeDelta::minutes(minute);
        let inventory: Vec<Value> = found
            .iter()
            .map(|repository| {
                let users = [user(repository.viewer, "pull", false)];
                let mut entry = inventory_entry(repository.name, false, &access("all", at, &users));
                entry["platform_id"] = json!(repository.number);
                entry
            })
            .collect();
        let scope = format!("{owner}/*");
        let Some(administrator) = administrator else {
            return post_sync(self.address, &scope, at, &inventory, &[]).await;
        };
        let mut body = sync_body(&scope, at, &inventory, &[]);
        body["owner_administrators"] =
            json!({ "coverage": "known", "read_at": at, "users": [administrator] });
        let (status, answer) = post_sync_body(self.address, &body).await;
        assert_eq!(status, 204, "{answer}");
    }

    async fn sync(&self, minute: i64, found: &[Listed]) {
        self.sync_owner("acme", Some(ADMINISTRATOR), minute, found)
            .await;
    }

    /// Reports one record of each kind for a repository.
    async fn report(&self, name: &str, mark: char) {
        let repository = format!("github.com/acme/{name}");
        let commit = commit(mark);
        for (point, status) in [("check", "PASS"), ("pre-commit", "FAIL")] {
            let mut attestation = attestation_envelope(
                &repository,
                &[point],
                &commit,
                std::slice::from_ref(&self.check),
                &[status],
            );
            attestation["attestation"]["rule_sets"] = json!([{
                "source": RULES, "path": "sets", "id": "base", "version": set_version(mark),
                "execution_points": [point]
            }]);
            assert_eq!(self.post("/v1/attestations", attestation).await, 201);
        }
        let push = json!({
            "repository": repository, "sender": "ci", "truncated": false,
            "commits": [{ "commit": commit, "run_ids": [] }],
            "ref_updates": [{ "ref": "refs/heads/main", "old": null, "new": commit }]
        });
        assert_eq!(self.post("/v1/pushes", push).await, 201);
        let release = json!({
            "repository": repository, "version": version(mark), "commit": commit,
            "sender": "ci", "auth_method": "api_key"
        });
        assert_eq!(self.post("/v1/facts/releases", release).await, 201);
        let deployment = json!({
            "target": "live", "repository": repository, "version": version(mark),
            "sender": "ops", "auth_method": "api_key"
        });
        assert_eq!(self.post("/v1/facts/deployments", deployment).await, 201);
    }

    async fn ignore(&self, name: &str) -> u16 {
        let setting = json!({
            "sender": "cockpit", "repository": format!("github.com/acme/{name}"),
            "mode": "ignored", "note": "Closing down.", "actor": VIEWER.to_string(),
            "actor_name": "Ada"
        });
        self.post("/v1/repositories/monitoring", setting).await
    }

    async fn read(&self, viewer: i64, path: &str) -> (u16, String) {
        let (address, path) = (self.address, path.to_owned());
        tokio::task::spawn_blocking(move || {
            get_as(address, &path, &[("X-Viewer-Id", &viewer.to_string())])
        })
        .await
        .expect("the read finishes")
    }

    async fn json(&self, viewer: i64, path: &str) -> Value {
        let (status, body) = self.read(viewer, path).await;
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str(&body).expect("a JSON body")
    }

    async fn overview(&self, viewer: i64, query: &str) -> Vec<Value> {
        let path = format!("/v1/repositories/overview?{query}");
        let body = self.json(viewer, &path).await;
        let validator = read_validator("repository-overview");
        assert!(validator.is_valid(&body), "{body}");
        body["repositories"].as_array().expect("entries").clone()
    }

    async fn attestations(&self) -> Vec<(String, String)> {
        sqlx::query_as("select id::text, commit_sha from attestations")
            .fetch_all(&self.pool)
            .await
            .expect("read the attestations")
    }

    async fn deployments(&self) -> Vec<i64> {
        sqlx::query_scalar("select id from deployment_events")
            .fetch_all(&self.pool)
            .await
            .expect("read the deployments")
    }

    /// The answers of the reads that name no repository: every list, count and report of an owner.
    async fn lists(&self, viewer: i64) -> String {
        let today = Utc::now().date_naive();
        let period = format!("from={}&to={today}", today - TimeDelta::days(1));
        let owner = "platform=github&host=github.com&owner=acme";
        let mut paths: Vec<String> = [
            "/v1/attestations",
            "/v1/attestations/latest",
            "/v1/repositories/overview?verdict=true&policy_changes=true",
            "/v1/repositories/completed-rule-sets",
            "/v1/releases/latest",
            "/v1/deployments",
        ]
        .map(str::to_owned)
        .to_vec();
        let rule = format!("rule_source={RULES}&rule_path=checks&rule_id=lint");
        paths.push(format!("/v1/attestations/count?{period}"));
        paths.push(format!("/v1/rules/usage?{rule}"));
        paths.push(format!("/v1/rules/failures?{rule}&{period}"));
        paths.push(format!(
            "/v1/rule-sets/compliance?source={RULES}&path=sets&id=base"
        ));
        paths.push(format!(
            "/v1/reports/rule-set-versions?rule_set_source={RULES}&rule_set_path=sets\
             &rule_set_id=base&{period}"
        ));
        for report in [
            "releases",
            "deployments",
            "state-changes",
            "compliance",
            "violations",
            "exemptions",
            "rule-effectiveness",
            "hook-friction",
            "hook-coverage",
        ] {
            paths.push(format!("/v1/reports/{report}?{owner}&{period}"));
            paths.push(format!("/v1/reports/{report}?all=true&{period}"));
        }
        self.answers(viewer, &paths).await
    }

    /// The answers of the reads that name a repository, a commit or a record, for every commit and
    /// record there is.
    async fn details(&self, viewer: i64, name: &str) -> String {
        let today = Utc::now().date_naive();
        let period = format!("from={}&to={today}", today - TimeDelta::days(1));
        let repository = encoded(name);
        let mut paths = vec![
            format!("/v1/attestations?repository={repository}"),
            format!("/v1/attestations/count?repository={repository}&{period}"),
            format!("/v1/attestations/newest-by-point?repository={repository}"),
            format!("/v1/repositories/policy?repository={repository}"),
            format!("/v1/repositories/monitoring-history?repository={repository}"),
            format!("/v1/releases?repository={repository}"),
            format!("/v1/releases/latest?repository={repository}"),
            format!("/v1/deployments?repository={repository}"),
            format!("/v1/reports/point-in-time?repository={repository}&date={today}"),
        ];
        for report in ["compliance", "exemptions", "hook-friction", "releases"] {
            paths.push(format!(
                "/v1/reports/{report}?repository={repository}&{period}"
            ));
        }
        for (id, commit) in self.attestations().await {
            paths.push(format!("/v1/attestations/{id}"));
            for read in [
                "commits/detail",
                "commits/pushes",
                "repositories/commit-evidence",
                "repositories/commit-verdict",
            ] {
                paths.push(format!(
                    "/v1/{read}?repository={repository}&commit={commit}"
                ));
            }
            let mark = commit.chars().next().expect("a commit");
            paths.push(format!(
                "/v1/releases/detail?repository={repository}&version={}",
                version(mark)
            ));
        }
        for id in self.deployments().await {
            paths.push(format!("/v1/deployments?before={id}"));
            paths.push(format!(
                "/v1/deployments?repository={repository}&before={id}"
            ));
        }
        self.answers(viewer, &paths).await
    }

    async fn answers(&self, viewer: i64, paths: &[String]) -> String {
        let mut answers = String::new();
        for path in paths {
            let (status, body) = self.read(viewer, path).await;
            let hidden_cursor = status == 400 && path.contains("before=");
            assert!(
                [200, 404].contains(&status) || hidden_cursor,
                "{path}: {status} {body}"
            );
            writeln!(answers, "{path}\n    {status} {body}").expect("write to a string");
        }
        answers
    }
}

/// Whether an answer, not a requested path, states something that was reported with the character.
fn states(answers: &str, mark: char) -> bool {
    let marks = [commit(mark), version(mark), set_version(mark)];
    answers
        .lines()
        .filter(|line| line.starts_with("    "))
        .any(|answer| marks.iter().any(|mark| answer.contains(mark)))
}

/// The entries that name a repository in any answer.
fn names(answers: &str, name: &str) -> bool {
    answers
        .lines()
        .filter(|line| line.starts_with("    "))
        .any(|answer| answer.contains(&format!("github.com/acme/{name}\"")))
}

fn repositories(entries: &[Value]) -> Vec<&str> {
    entries
        .iter()
        .map(|entry| entry["repository"].as_str().expect("a name"))
        .collect()
}

// @verifies REQ-0187, REQ-0188: a renamed repository is one entry with the records of both names under the new one, and its former name still leads to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_repository_continues_under_its_new_name() {
    let world = World::start().await;
    world.sync(1, &[listed("before", 7, VIEWER)]).await;
    world.report("before", 'a').await;
    world.sync(2, &[listed("after", 7, VIEWER)]).await;
    world.report("after", 'b').await;
    world.report("before", 'c').await;

    let overview = world.overview(VIEWER, "include_deleted=true").await;
    assert_eq!(repositories(&overview), ["github.com/acme/after"]);
    assert_eq!(overview[0]["latest_release"]["version"], version('c'));
    assert!(overview[0].get("repository_id").is_none());
    for name in ["before", "after"] {
        let details = world.details(VIEWER, name).await;
        for mark in ['a', 'b', 'c'] {
            assert!(states(&details, mark), "{name} {mark}: {details}");
        }
        let releases = world
            .json(
                VIEWER,
                &format!("/v1/releases?repository={}", encoded(name)),
            )
            .await;
        assert_eq!(
            repositories(releases.as_array().expect("releases")),
            ["github.com/acme/after"; 3]
        );
        assert!(!names(&details, "before"), "{details}");
    }
}

// @verifies REQ-0187, REQ-0080: neither repository of a reused name shows anything of the other to its viewers in any read, and the earlier one is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_reused_name_keeps_the_repositories_and_their_viewers_apart() {
    let world = World::start().await;
    world
        .sync(1, &[listed("shop", 7, FORMER), listed("other", 9, FORMER)])
        .await;
    world.report("shop", 'a').await;
    world
        .sync(2, &[listed("shop", 8, VIEWER), listed("other", 9, FORMER)])
        .await;

    let fresh = world.overview(VIEWER, "").await;
    assert_eq!(repositories(&fresh), ["github.com/acme/shop"]);
    assert_eq!(fresh[0]["state"], "never_integrated");
    assert_eq!(fresh[0]["latest_release"], Value::Null);
    world.report("shop", 'b').await;

    for viewer in [VIEWER, FORMER, STRANGER] {
        let answers = world.lists(viewer).await + &world.details(viewer, "shop").await;
        assert!(!states(&answers, 'a'), "{viewer}: {answers}");
        assert_eq!(
            states(&answers, 'b'),
            viewer == VIEWER,
            "{viewer}: {answers}"
        );
        assert_eq!(
            names(&answers, "shop"),
            viewer == VIEWER,
            "{viewer}: {answers}"
        );
    }

    assert_eq!(
        repositories(&world.overview(ADMINISTRATOR, "").await),
        NOTHING
    );
    let deleted = world.overview(ADMINISTRATOR, "include_deleted=true").await;
    assert_eq!(repositories(&deleted), ["github.com/acme/shop"]);
    assert!(deleted[0]["deleted_at"].is_string());
    assert!(deleted[0]["repository_id"].is_string());
    assert_eq!(deleted[0]["latest_release"]["version"], version('a'));
    let details = world.details(ADMINISTRATOR, "shop").await;
    assert!(
        !names(&details, "shop") || !states(&details, 'b'),
        "the administrator is not listed for the new repository: {details}"
    );
}

// @verifies REQ-0187, REQ-0080: a deleted repository is visible to the administrators of its owner alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_repository_is_visible_to_administrators_of_its_owner() {
    let world = World::start().await;
    world.sync(1, &[listed("gone", 7, VIEWER)]).await;
    world.report("gone", 'a').await;
    world.sync(2, &[]).await;
    world.sync_owner("other", Some(STRANGER), 2, &[]).await;

    for viewer in [VIEWER, STRANGER] {
        let answers = world.lists(viewer).await + &world.details(viewer, "gone").await;
        assert!(!states(&answers, 'a'), "{viewer}: {answers}");
    }
    assert_eq!(
        repositories(&world.overview(ADMINISTRATOR, "").await),
        NOTHING
    );
    let deleted = world.overview(ADMINISTRATOR, "include_deleted=true").await;
    assert_eq!(repositories(&deleted), ["github.com/acme/gone"]);
    assert!(deleted[0].get("repository_id").is_none());
    // @verifies REQ-0193: a deleted repository has no conditions.
    assert!(deleted[0].get("conditions").is_none(), "{deleted:?}");
    assert!(states(&world.details(ADMINISTRATOR, "gone").await, 'a'));
}

// @verifies REQ-0189, REQ-0080: a repository that no collector registered is in no list, count or report, and only an administrator of the owner its name states reads it by its name and asks the overview for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_unverified_repository_is_visible_only_to_administrators_who_ask_for_it() {
    let world = World::start().await;
    world.sync(1, &[listed("app", 7, VIEWER)]).await;
    world.sync_owner("other", Some(STRANGER), 1, &[]).await;
    world.report("ghost", 'a').await;

    for viewer in [VIEWER, FORMER, STRANGER] {
        let answers = world.lists(viewer).await + &world.details(viewer, "ghost").await;
        assert!(!states(&answers, 'a'), "{viewer}: {answers}");
        assert!(!names(&answers, "ghost"), "{viewer}: {answers}");
        let asked = world.overview(viewer, "include_unverified=true").await;
        assert!(!repositories(&asked).contains(&"github.com/acme/ghost"));
    }

    let lists = world.lists(ADMINISTRATOR).await;
    assert!(!states(&lists, 'a') && !names(&lists, "ghost"), "{lists}");
    assert!(states(&world.details(ADMINISTRATOR, "ghost").await, 'a'));
    assert_eq!(
        repositories(&world.overview(ADMINISTRATOR, "").await),
        NOTHING
    );
    let asked = world
        .overview(ADMINISTRATOR, "include_unverified=true")
        .await;
    assert_eq!(repositories(&asked), ["github.com/acme/ghost"]);
    assert_eq!(asked[0]["unverified"], true);
    // @verifies REQ-0193: an unverified repository has no conditions.
    assert!(asked[0].get("conditions").is_none(), "{asked:?}");
    assert_eq!(asked[0]["managed"], false);
    assert_eq!(asked[0]["platform"], Value::Null);
    assert_eq!(asked[0]["state"], "unknown");
    assert_eq!(asked[0]["latest_release"]["version"], version('a'));
    let filtered = world
        .overview(
            ADMINISTRATOR,
            "include_unverified=true&property=tier&value=gold",
        )
        .await;
    assert_eq!(repositories(&filtered), NOTHING);
}

// @verifies REQ-0080, REQ-0189: without any platform sync nobody sees a repository, whatever senders reported.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_collector_nobody_sees_a_repository() {
    let world = World::start().await;
    world.report("ghost", 'a').await;

    for viewer in [VIEWER, ADMINISTRATOR] {
        let answers = world.lists(viewer).await + &world.details(viewer, "ghost").await;
        assert!(!states(&answers, 'a'), "{viewer}: {answers}");
        let asked = world.overview(viewer, "include_unverified=true").await;
        assert_eq!(repositories(&asked), NOTHING);
    }
}

type Kept = Vec<(String, i64)>;

async fn kept(pool: &PgPool) -> Kept {
    sqlx::query_as(
        "select 'days', coalesce(sum(runs), 0)::bigint from rule_result_days
         union all select 'totals', coalesce(sum(runs), 0)::bigint from rule_result_totals
         union all select 'commits', count(*) from commit_summaries
         union all select 'attestations', count(*) from repository_current_attestations
         union all select 'releases', count(*) from repository_current_releases
         union all select 'deployments', count(*) from repository_current_deployments
         union all select 'repositories', count(*) from repositories",
    )
    .fetch_all(pool)
    .await
    .expect("read the kept state")
}

// @verifies REQ-0188: records that arrive under the new name before the sync that renames the repository count once and become the newest of the repository.
#[tokio::test(flavor = "multi_thread")]
async fn records_that_arrive_before_the_rename_are_counted_once() {
    let world = World::start().await;
    world.sync(1, &[listed("before", 7, VIEWER)]).await;
    world.report("before", 'a').await;
    world.report("after", 'b').await;
    world.sync(2, &[listed("after", 7, VIEWER)]).await;

    let expected: Kept = [
        ("days", 4),
        ("totals", 4),
        ("commits", 2),
        ("attestations", 2),
        ("releases", 1),
        ("deployments", 1),
        ("repositories", 1),
    ]
    .map(|(kind, count)| (kind.to_owned(), count))
    .to_vec();
    assert_eq!(kept(&world.pool).await, expected);
    let overview = world.overview(VIEWER, "").await;
    assert_eq!(overview[0]["latest_release"]["version"], version('b'));
    assert_eq!(overview[0]["latest_check"]["commit"], commit('b'));
}

// @verifies REQ-0187, REQ-0083: the monitoring setting and its history follow a rename and are not those of a repository that takes the name.
#[tokio::test(flavor = "multi_thread")]
async fn the_monitoring_setting_belongs_to_the_repository() {
    let world = World::start().await;
    for (minute, name) in [(1, "before"), (2, "after")] {
        world.sync(minute, &[listed(name, 7, VIEWER)]).await;
        sqlx::query(
            "update repository_access_users set permission = 'admin', administrator = true",
        )
        .execute(&world.pool)
        .await
        .expect("make the viewer an administrator");
        if minute == 1 {
            assert_eq!(world.ignore("before").await, 204);
        }
    }
    assert_eq!(world.overview(VIEWER, "").await[0]["monitoring"], "ignored");

    world
        .sync(
            3,
            &[listed("after", 7, VIEWER), listed("before", 8, VIEWER)],
        )
        .await;
    let overview = world.overview(VIEWER, "").await;
    assert_eq!(
        repositories(&overview),
        ["github.com/acme/after", "github.com/acme/before"]
    );
    assert_eq!(overview[0]["monitoring"], "ignored");
    assert_eq!(overview[1]["monitoring"], "full");
    for (name, events) in [("after", 1), ("before", 0)] {
        let history = world
            .json(
                VIEWER,
                &format!(
                    "/v1/repositories/monitoring-history?repository={}",
                    encoded(name)
                ),
            )
            .await;
        assert_eq!(history.as_array().map(Vec::len), Some(events), "{name}");
    }
    assert_eq!(world.ignore("unknown").await, 404);
}

// @verifies REQ-0188: ingest under a former, a current and an unknown name while syncs rename and merge neither deadlocks nor loses or repeats a record.
#[tokio::test(flavor = "multi_thread")]
async fn ingest_and_syncs_do_not_deadlock() {
    let world = World::start().await;
    let even = [listed("left", 7, VIEWER), listed("right", 8, VIEWER)];
    let odd = [listed("next", 7, VIEWER), listed("left", 8, VIEWER)];
    world.sync_owner("acme", None, 0, &even).await;
    let syncs = async {
        for minute in 1..12 {
            world
                .sync_owner(
                    "acme",
                    None,
                    minute,
                    if minute % 2 == 0 { &even } else { &odd },
                )
                .await;
        }
    };
    let ingest = |name: &'static str| {
        let world = &world;
        async move {
            for number in 0..20 {
                let attestation = attestation_with_results(
                    &format!("github.com/acme/{name}"),
                    &["check"],
                    &format!("{number:040x}"),
                    &[json!({ "id": "lint", "kind": "check", "status": "PASS" })],
                );
                assert_eq!(world.post("/v1/attestations", attestation).await, 201);
            }
        }
    };
    tokio::join!(syncs, ingest("left"), ingest("right"), ingest("next"));

    let counted: Vec<(i64,)> = sqlx::query_as(
        "select count(*) from attestations
         union all select sum(runs)::bigint from rule_result_totals
         union all select count(*) from repositories",
    )
    .fetch_all(&world.pool)
    .await
    .expect("count the records");
    assert_eq!(counted, [(60,), (60,), (2,)]);
}
