//! Policies and bindings that stay with their repository when its name changes.

mod support {
    pub mod bare_envelope;
    pub mod envelope;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
    pub mod read_schema;
}

use chrono::{DateTime, Days, TimeDelta, Utc};
use ledger::config::OverviewConfig;
use ledger::{backfill, http};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::bare_envelope::bare_attestation_envelope;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{TestDatabase, migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use support::read_schema::read_validator;
use tokio::net::TcpListener;

/// Administers the owners `o` and `p`, or `o` alone.
const ADMINISTRATOR: &str = "5";
const ADMINISTRATOR_OF_O: &str = "6";
/// Reads every repository of `o`, or only the one that took a name.
const READER: &str = "1";
const NEWCOMER: &str = "9";
const POLICY: &str = "path=.&ref=refs%2Fheads%2Fmain";

struct World {
    address: SocketAddr,
    pool: PgPool,
    start: DateTime<Utc>,
    _database: TestDatabase,
}

/// A repository in a sync: its name, its number and who may pull it.
type Repository<'a> = (&'a str, i64, &'a [i64]);

const APP: Repository<'static> = ("app", 1, &[1, 5, 6]);
/// `app` for viewers of whom only `READER` sees the policy repository.
const SHARED_APP: Repository<'static> = ("app", 1, &[1, 5, 6, 9]);
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const FORMER: &str = "github.com/o/policies";
const CURRENT: &str = "github.com/o/governance";

impl World {
    async fn start() -> Self {
        let database = migrated_postgres().await;
        let pool = migrated_pool(&database).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        Self {
            address,
            pool,
            start: sync_now() - TimeDelta::minutes(20),
            _database: database,
        }
    }

    fn at(&self, minute: i64) -> DateTime<Utc> {
        self.start + TimeDelta::minutes(minute)
    }

    fn inventory(at: DateTime<Utc>, repositories: &[Repository<'_>]) -> Vec<Value> {
        repositories
            .iter()
            .map(|(name, number, readers)| {
                let users: Vec<Value> = readers.iter().map(|id| user(*id, "pull", false)).collect();
                let mut entry = inventory_entry(name, false, &access("all", at, &users));
                entry["platform_id"] = json!(number);
                entry
            })
            .collect()
    }

    /// Syncs an owner whose administrators the collector cannot read.
    async fn sync_unadministered(&self, minute: i64, owner: &str, repositories: &[Repository<'_>]) {
        let at = self.at(minute);
        let inventory = Self::inventory(at, repositories);
        post_sync(self.address, &format!("{owner}/*"), at, &inventory, &[]).await;
    }

    async fn sync(&self, minute: i64, owner: &str, repositories: &[Repository<'_>]) {
        let at = self.at(minute);
        let inventory = Self::inventory(at, repositories);
        let mut body = sync_body(&format!("{owner}/*"), at, &inventory, &[]);
        let administrators = if owner == "o" {
            json!([5, 6])
        } else {
            json!([5])
        };
        body["owner_administrators"] =
            json!({ "coverage": "known", "read_at": at, "users": administrators });
        let (status, receipt) = post_sync_body(self.address, &body).await;
        assert_eq!(status, 204, "{receipt}");
    }

    async fn post(&self, route: &'static str, body: Value) -> Value {
        let address = self.address;
        let (status, body) =
            tokio::task::spawn_blocking(move || post(address, route, &body.to_string()))
                .await
                .expect("the write finishes");
        assert!(matches!(status, 200 | 204), "{route}: {status} {body}");
        serde_json::from_str(&body).unwrap_or(Value::Null)
    }

    /// Registers the policy that requires `minimum` of the Rule Set, and returns the outcome.
    async fn register(&self, source: &str, minimum: &str) -> Value {
        self.register_with_waivers(source, minimum, json!([])).await
    }

    async fn register_with_waivers(&self, source: &str, minimum: &str, waivers: Value) -> Value {
        let receipt = self
            .post(
                "/v1/policy-registrations",
                json!({
                    "sender": source, "ref": "refs/heads/main",
                    "policies": [{
                        "source": source, "path": ".", "commit": "a".repeat(40),
                        "document": {
                            "kind": "please-behave/policy", "format": 2,
                            "classes": { "every": { "type": "all" } },
                            "assignments": [{
                                "rule_set": { "source": "github.com/o/sets", "path": ".", "id": "base" },
                                "classes": ["every"],
                                "stages": [{ "date": "2026-01-01", "minimum_version": minimum }]
                            }],
                            "waivers": waivers
                        }
                    }]
                }),
            )
            .await;
        receipt["outcomes"][0]["outcome"].clone()
    }

    async fn change_binding(&self, route: &'static str, owner: &str, source: &str) {
        self.post(
            route,
            json!({
                "sender": "cockpit",
                "owner": { "platform": "github", "host": "github.com", "owner": owner },
                "policy": { "source": source, "path": ".", "ref": "refs/heads/main" },
                "actor": "5", "actor_name": "Ada"
            }),
        )
        .await;
    }

    async fn bind(&self, source: &str) {
        self.change_binding("/v1/policy-bindings", "o", source)
            .await;
    }

    async fn unbind(&self, source: &str) {
        self.change_binding("/v1/policy-bindings/remove", "o", source)
            .await;
    }

    async fn get(&self, path: String, viewer: &'static str) -> (u16, String) {
        let address = self.address;
        tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", viewer)]))
            .await
            .expect("the read finishes")
    }

    async fn read(&self, path: String, viewer: &'static str) -> Value {
        let (status, body) = self.get(path.clone(), viewer).await;
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str(&body).expect("a JSON body")
    }

    /// The source and `deleted_at` of each binding.
    async fn bindings(&self, viewer: &'static str) -> Vec<(String, Value)> {
        let body = self
            .read(
                "/v1/policy-bindings?platform=github&host=github.com&owner=o".to_owned(),
                viewer,
            )
            .await;
        assert!(read_validator("policy-bindings").is_valid(&body), "{body}");
        body["bindings"]
            .as_array()
            .expect("the bindings")
            .iter()
            .map(|binding| {
                (
                    text(&binding["policy"]["source"]),
                    binding["deleted_at"].clone(),
                )
            })
            .collect()
    }

    /// The source and the minimum in force of each policy in the summary of the owner.
    async fn summary(&self) -> Vec<(String, String)> {
        let body = self
            .read(
                "/v1/policy-bindings/summary?platform=github&host=github.com&owner=o".to_owned(),
                READER,
            )
            .await;
        body["policies"]
            .as_array()
            .expect("the policies")
            .iter()
            .map(|policy| {
                let assignment = &policy["assignments"][0];
                assert_eq!(
                    assignment["outcomes"]["no_evidence"],
                    assignment["repositories"]
                );
                assert_ne!(assignment["repositories"], 0, "{policy}");
                (
                    text(&policy["source"]),
                    text(&assignment["stage"]["minimum_version"]),
                )
            })
            .collect()
    }

    /// The source of the policy and the minimum that `app` has to meet.
    async fn required(&self) -> Option<(String, String)> {
        let body = self
            .read(
                "/v1/repositories/policy?repository=github.com%2Fo%2Fapp".to_owned(),
                READER,
            )
            .await;
        let minimum = body["sets"].get(0)?["minimum"].clone();
        Some((
            text(&minimum["policy"]["source"]),
            text(&minimum["version"]),
        ))
    }

    /// The registrations of the policy that the viewer reads under a name.
    async fn registrations(&self, source: &str, viewer: &'static str) -> Vec<String> {
        let body = self
            .read(
                format!("/v1/policy-registrations?source={source}&{POLICY}"),
                viewer,
            )
            .await;
        body["registrations"]
            .as_array()
            .expect("the registrations")
            .iter()
            .map(|state| text(&state["registration"]))
            .collect()
    }

    /// Attests and releases a commit of `app`.
    async fn release_app(&self) {
        let app = "github.com/o/app";
        let report = bare_attestation_envelope(app, &["check"], COMMIT, &["PASS"]);
        self.post_created("/v1/attestations", report).await;
        self.post_created(
            "/v1/facts/releases",
            json!({
                "repository": app, "version": "1.0", "commit": COMMIT, "sender": "ci",
                "auth_method": "api_key"
            }),
        )
        .await;
    }

    async fn post_created(&self, route: &'static str, body: Value) {
        let address = self.address;
        let (status, body) =
            tokio::task::spawn_blocking(move || post(address, route, &body.to_string()))
                .await
                .expect("the write finishes");
        assert!((200..300).contains(&status), "{route}: {status} {body}");
    }

    /// The source of each event of the binding history of `o`, newest first.
    async fn history(&self, viewer: &'static str) -> Vec<(String, String)> {
        let body = self
            .read(
                "/v1/policy-bindings?platform=github&host=github.com&owner=o".to_owned(),
                viewer,
            )
            .await;
        body["history"]
            .as_array()
            .expect("the events")
            .iter()
            .map(|event| (text(&event["event"]), text(&event["policy"]["source"])))
            .collect()
    }

    async fn kept_outcomes(&self) -> Vec<(String, String)> {
        sqlx::query_as(
            "select r.name, s.outcome
             from repository_policy_summaries as s join repositories as r on r.id = s.repository_id
             order by r.name",
        )
        .fetch_all(&self.pool)
        .await
        .expect("read the kept summaries")
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("a text: {value}"))
        .to_owned()
}

fn pair(one: &str, other: &str) -> (String, String) {
    (one.to_owned(), other.to_owned())
}

fn not_deleted(source: &str) -> (String, Value) {
    (source.to_owned(), Value::Null)
}

// @verifies REQ-0191, REQ-0095: the policy of a renamed repository keeps its history and bindings, new states apply under any of its names, and every read shows the current one.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_policy_repository_keeps_its_policies_and_bindings() {
    let world = World::start().await;
    world.sync(1, "o", &[APP, ("policies", 7, &[1])]).await;
    assert_eq!(
        world.register("github.com/o/policies", "1.0").await,
        "created"
    );
    world.bind("github.com/o/policies").await;
    assert_eq!(
        world.summary().await,
        [pair("github.com/o/policies", "1.0")]
    );

    world.sync(2, "o", &[APP, ("governance", 7, &[1])]).await;

    assert_eq!(
        world.summary().await,
        [pair("github.com/o/governance", "1.0")]
    );
    assert_eq!(
        world.bindings(READER).await,
        [not_deleted("github.com/o/governance")]
    );
    assert_eq!(
        world.register("github.com/o/governance", "1.0").await,
        "unchanged"
    );
    assert_eq!(
        world.register("github.com/o/governance", "2.0").await,
        "created"
    );
    assert_eq!(
        world.summary().await,
        [pair("github.com/o/governance", "2.0")]
    );
    assert_eq!(
        world.required().await,
        Some(pair("github.com/o/governance", "2.0"))
    );
    assert_eq!(
        world.register("GitHub.com/O/Policies", "3.0").await,
        "created"
    );
    assert_eq!(
        world.required().await,
        Some(pair("github.com/o/governance", "3.0"))
    );

    let states = world.registrations("github.com/o/governance", READER).await;
    assert_eq!(states.len(), 3);
    assert_eq!(
        world.registrations("github.com/o/policies", READER).await,
        states
    );
    let detail = world
        .read(
            format!(
                "/v1/policy-registrations/detail?source=github.com/o/policies&{POLICY}&registration={}",
                states[2]
            ),
            READER,
        )
        .await;
    assert_eq!(detail["source"], "github.com/o/governance");

    // Nothing to change under either name, and one event for the binding that ends.
    world.bind("github.com/o/governance").await;
    world.unbind("github.com/o/policies").await;
    assert_eq!(world.bindings(READER).await, []);
    assert_eq!(world.required().await, None);
    let events = world.history(READER).await;
    assert_eq!(
        events,
        [
            pair("unbound", "github.com/o/governance"),
            pair("bound", "github.com/o/governance")
        ]
    );
}

// @verifies REQ-0191: the filters of the overview and the policy scope of the reports accept every name of the policy repository.
#[tokio::test(flavor = "multi_thread")]
async fn filters_accept_every_name_of_the_policy_repository() {
    let world = World::start().await;
    world.sync(1, "o", &[APP, ("policies", 7, &[1])]).await;
    world.register("github.com/o/policies", "1.0").await;
    world.bind("github.com/o/policies").await;
    world.sync(2, "o", &[APP, ("governance", 7, &[1])]).await;
    let today = Utc::now().date_naive();
    let yesterday = today.checked_sub_days(Days::new(1)).expect("a day");

    for (source, listed) in [
        ("github.com/o/policies", 2),
        ("github.com/o/governance", 2),
        ("GitHub.com/O/Governance", 2),
        ("github.com/o/app", 0),
    ] {
        for filter in [
            format!(
                "policy_source={source}&policy_path=.&policy_ref=refs/heads/main&assignment=0&outcome=no_evidence"
            ),
            format!("class_source={source}&class_path=.&class_ref=refs/heads/main&class_id=every"),
        ] {
            let overview = world
                .read(format!("/v1/repositories/overview?{filter}"), READER)
                .await;
            assert_eq!(
                overview["repositories"].as_array().map(Vec::len),
                Some(listed),
                "{filter}"
            );
        }
        for scope in ["policy", "class"] {
            let class = if scope == "class" {
                "&class_id=every"
            } else {
                ""
            };
            let report = world
                .read(
                    format!(
                        "/v1/reports/exemptions?{scope}_source={source}&{scope}_path=.\
                         &{scope}_ref=refs/heads/main{class}&from={yesterday}&to={today}"
                    ),
                    READER,
                )
                .await;
            assert_eq!(report["repositories"], listed, "{scope} {source}");
        }
    }

    for path in [
        format!("/v1/policy-bindings/as-of?platform=github&host=github.com&owner=o&date={today}"),
        format!("/v1/reports/point-in-time?repository=github.com/o/app&date={today}"),
    ] {
        let read = world.read(path, READER).await;
        assert_eq!(read["policies"][0]["source"], "github.com/o/governance");
    }
}

// @verifies REQ-0191: a repository that takes the name of a deleted policy repository starts without its policies, its viewers do not see them, and both policies can be bound and unbound.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_that_takes_the_name_does_not_take_the_policies() {
    let world = World::start().await;
    world.sync(1, "o", &[APP, ("policies", 7, &[1])]).await;
    world.register("github.com/o/policies", "1.0").await;
    world.bind("github.com/o/policies").await;
    let [earlier] = &world.registrations("github.com/o/policies", READER).await[..] else {
        panic!("one state");
    };

    world.sync(2, "o", &[APP, ("policies", 8, &[1, 9])]).await;

    for viewer in [NEWCOMER, READER, ADMINISTRATOR] {
        assert_eq!(
            world.registrations("github.com/o/policies", viewer).await,
            Vec::<String>::new()
        );
        let detail = format!(
            "/v1/policy-registrations/detail?source=github.com/o/policies&{POLICY}&registration={earlier}"
        );
        assert_eq!(world.get(detail, viewer).await.0, 404);
    }
    assert_eq!(
        world.required().await,
        Some(pair("github.com/o/policies", "1.0"))
    );

    assert_eq!(
        world.register("github.com/o/policies", "2.0").await,
        "created"
    );
    assert_eq!(
        world.required().await,
        Some(pair("github.com/o/policies", "1.0"))
    );
    assert_eq!(
        world
            .registrations("github.com/o/policies", NEWCOMER)
            .await
            .len(),
        1
    );
    world.bind("github.com/o/policies").await;
    assert_eq!(
        world.summary().await,
        [
            pair("github.com/o/policies", "1.0"),
            pair("github.com/o/policies", "2.0")
        ]
    );
    assert_eq!(
        world.bindings(ADMINISTRATOR).await,
        [
            ("github.com/o/policies".to_owned(), json!(world.at(2))),
            not_deleted("github.com/o/policies")
        ]
    );

    world.unbind("github.com/o/policies").await;
    assert_eq!(
        world.summary().await,
        [pair("github.com/o/policies", "1.0")]
    );
    world.unbind("github.com/o/policies").await;
    assert_eq!(world.required().await, None);
}

// @verifies REQ-0191, REQ-0186: the policy of a deleted repository stays in force, and only a viewer who may see the deleted repository learns that it is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_policy_repository_keeps_its_policy_in_force() {
    const SOURCE: &str = "github.com/p/policies";
    let world = World::start().await;
    world.sync(1, "o", &[APP]).await;
    world.sync(1, "p", &[("policies", 7, &[1])]).await;
    world.register(SOURCE, "1.0").await;
    world.bind(SOURCE).await;

    world.sync(2, "p", &[]).await;
    world.sync(3, "o", &[APP]).await;

    assert_eq!(world.required().await, Some(pair(SOURCE, "1.0")));
    assert_eq!(
        world.bindings(ADMINISTRATOR).await,
        [(SOURCE.to_owned(), json!(world.at(2)))]
    );
    assert_eq!(world.registrations(SOURCE, ADMINISTRATOR).await.len(), 1);
    for viewer in [READER, ADMINISTRATOR_OF_O] {
        assert_eq!(world.bindings(viewer).await, [not_deleted(SOURCE)]);
        assert_eq!(
            world.registrations(SOURCE, viewer).await,
            Vec::<String>::new()
        );
    }

    world.sync(4, "p", &[("policies", 7, &[1])]).await;
    assert_eq!(world.bindings(ADMINISTRATOR).await, [not_deleted(SOURCE)]);
}

// @verifies REQ-0191, REQ-0093, REQ-0188: a policy bound and registered under a name that no sync has reported applies, and becomes one with that of the repository it turns out to be, for every owner that bound it.
#[tokio::test(flavor = "multi_thread")]
async fn policies_registered_before_the_sync_of_a_rename_are_merged() {
    let world = World::start().await;
    world.sync(1, "o", &[APP]).await;
    world
        .sync_unadministered(1, "p", &[("policies", 7, &[1])])
        .await;
    world.register("github.com/p/policies", "1.0").await;
    world.bind("github.com/p/governance").await;
    assert_eq!(world.required().await, None);
    world
        .sync_unadministered(2, "p", &[("policies", 7, &[1])])
        .await;

    world
        .sync_unadministered(3, "p", &[("governance", 7, &[1])])
        .await;

    assert_eq!(
        world.required().await,
        Some(pair("github.com/p/governance", "1.0"))
    );
    assert_eq!(
        world.kept_outcomes().await,
        [pair("github.com/o/app", "no_evidence")]
    );

    world.register("github.com/p/rules", "2.0").await;
    assert_eq!(
        world.required().await,
        Some(pair("github.com/p/governance", "1.0"))
    );
    world
        .sync_unadministered(4, "p", &[("rules", 7, &[1])])
        .await;
    assert_eq!(
        world.required().await,
        Some(pair("github.com/p/rules", "2.0"))
    );
    assert_eq!(world.summary().await, [pair("github.com/p/rules", "2.0")]);
}

// @verifies REQ-0191, REQ-0167: the policy state of the release before, which followed the name, is computed again once.
#[tokio::test(flavor = "multi_thread")]
async fn the_kept_policy_state_of_binding_owners_is_backfilled() {
    let world = World::start().await;
    world.sync(1, "o", &[APP]).await;
    world.register("github.com/p/policies", "1.0").await;
    world.bind("github.com/p/policies").await;
    let kept = world.kept_outcomes().await;
    assert_eq!(kept, [pair("github.com/o/app", "no_evidence")]);
    sqlx::raw_sql(
        "delete from repository_policy_requirements; delete from repository_policy_summaries",
    )
    .execute(&world.pool)
    .await
    .expect("forget the kept state");

    backfill::run_pending(&world.pool, &OverviewConfig::default())
        .await
        .expect("backfill");

    assert_eq!(world.kept_outcomes().await, kept);
}

/// Every read that names the policy, with the names it shows.
async fn named_policies(world: &World, viewer: &'static str) -> Vec<(String, Vec<Value>)> {
    let today = Utc::now().date_naive();
    let owner = "platform=github&host=github.com&owner=o";
    let app = "repository=github.com/o/app";
    let mut answers = Vec::new();
    for (path, pointers) in [
        (
            format!("/v1/policy-bindings?{owner}"),
            &["/bindings/0/policy/source", "/history/0/policy/source"][..],
        ),
        (
            format!("/v1/policy-bindings/summary?{owner}"),
            &["/policies/0/source"],
        ),
        (
            format!("/v1/policy-bindings/as-of?{owner}&date={today}"),
            &["/policies/0/source"],
        ),
        (
            format!("/v1/repositories/policy?{app}"),
            &[
                "/sets/0/minimum/policy/source",
                "/sets/0/waiver/policy/source",
            ],
        ),
        (
            format!("/v1/repositories/commit-verdict?{app}&commit={COMMIT}"),
            &["/sets/0/policy/source"],
        ),
        (
            format!("/v1/releases/detail?{app}&version=1.0"),
            &["/verdict/sets/0/policy/source"],
        ),
        (
            format!("/v1/reports/point-in-time?{app}&date={today}"),
            &["/policies/0/source", "/sets/0/policy/source"],
        ),
        (
            format!("/v1/reports/exemptions?{app}&from={today}&to={today}"),
            &[
                "/exemptions/0/waiver/policy/source",
                "/exemptions/0/waiver/sender",
            ],
        ),
    ] {
        let body = world.read(path.clone(), viewer).await;
        let names: Vec<Value> = pointers
            .iter()
            .map(|pointer| body.pointer(pointer).cloned().unwrap_or_default())
            .collect();
        if viewer != READER {
            assert!(!body.to_string().contains("governance"), "{path}: {body}");
        }
        answers.push((path, names));
    }
    answers
}

// @verifies REQ-0192: after a rename every read shows the current name of the policy repository to a viewer who sees it, and to any other viewer the name it was bound under.
#[tokio::test(flavor = "multi_thread")]
async fn only_viewers_of_the_policy_repository_learn_its_current_name() {
    let world = World::start().await;
    let waivers = json!([{
        "repository": "github.com/o/app",
        "rule_set": { "source": "github.com/o/sets", "path": ".", "id": "base" },
        "reason": "Migration.", "expires": "2999-01-01"
    }]);
    world
        .sync(1, "o", &[SHARED_APP, ("policies", 7, &[1])])
        .await;
    world.register(FORMER, "1.0").await;
    world.bind(FORMER).await;
    world
        .sync(2, "o", &[SHARED_APP, ("governance", 7, &[1])])
        .await;
    world.register_with_waivers(CURRENT, "2.0", waivers).await;
    world.release_app().await;

    for (viewer, name) in [
        (READER, CURRENT),
        (NEWCOMER, FORMER),
        (ADMINISTRATOR, FORMER),
    ] {
        for (path, names) in named_policies(&world, viewer).await {
            assert!(names.iter().all(|shown| shown == name), "{path}: {names:?}");
        }
    }

    // The policy is unbound under the only name that its administrator reads.
    world.unbind(CURRENT).await;
    assert_eq!(world.bindings(ADMINISTRATOR).await, [not_deleted(FORMER)]);
    world.unbind(FORMER).await;
    assert_eq!(world.bindings(ADMINISTRATOR).await, []);
    for (viewer, name) in [(READER, CURRENT), (NEWCOMER, FORMER)] {
        assert_eq!(
            world.history(viewer).await,
            [pair("unbound", name), pair("bound", name)]
        );
    }
}

// @verifies REQ-0192: a viewer who cannot see the policy repository filters by the name it was bound under, and the current one finds as little as a name that no repository has.
#[tokio::test(flavor = "multi_thread")]
async fn filters_do_not_confirm_the_current_name() {
    let world = World::start().await;
    world
        .sync(1, "o", &[SHARED_APP, ("policies", 7, &[1])])
        .await;
    world.register(FORMER, "1.0").await;
    world.bind(FORMER).await;
    world
        .sync(2, "o", &[SHARED_APP, ("governance", 7, &[1])])
        .await;
    let today = Utc::now().date_naive();
    let paths = |source: &str| {
        let class =
            format!("class_source={source}&class_path=.&class_ref=refs/heads/main&class_id=every");
        let policy = format!("policy_source={source}&policy_path=.&policy_ref=refs/heads/main");
        let days = format!("from={today}&to={today}");
        [
            format!("/v1/repositories/overview?{class}"),
            format!("/v1/repositories/overview?{policy}&assignment=0"),
            format!("/v1/repositories/overview?{policy}&assignment=0&{class}"),
            format!("/v1/reports/exemptions?{class}&{days}"),
            format!("/v1/reports/exemptions?{policy}&{days}"),
            format!("/v1/reports/compliance?{policy}&{days}"),
            format!("/v1/policy-registrations?source={source}&{POLICY}"),
        ]
    };
    let found = |body: &Value| match &body["repositories"] {
        Value::Array(repositories) => repositories.len() as u64,
        count => count.as_u64().unwrap_or_default(),
    };

    for ((former, current), unknown) in paths(FORMER)
        .into_iter()
        .zip(paths(CURRENT))
        .zip(paths("github.com/o/unknown"))
    {
        let nothing = world.read(unknown, NEWCOMER).await;
        assert_eq!(
            world.read(current.clone(), NEWCOMER).await,
            nothing,
            "{current}"
        );
        if former.contains("registrations") {
            assert_eq!(world.read(former, NEWCOMER).await, nothing);
            continue;
        }
        assert_eq!(
            found(&world.read(former.clone(), NEWCOMER).await),
            1,
            "{former}"
        );
        for path in [former, current] {
            assert_ne!(found(&world.read(path.clone(), READER).await), 0, "{path}");
        }
    }

    // Another repository takes the former name: the viewer still finds the policy they read there.
    world
        .sync(
            3,
            "o",
            &[SHARED_APP, ("governance", 7, &[1]), ("policies", 8, &[9])],
        )
        .await;
    let [_, assigned, ..] = paths(FORMER);
    assert_ne!(found(&world.read(assigned.clone(), NEWCOMER).await), 0);
    assert_eq!(found(&world.read(assigned, READER).await), 0);
    world.unbind(FORMER).await;
    assert_eq!(world.bindings(ADMINISTRATOR).await, []);
}

// @verifies REQ-0192: owners that bound one policy under different names each keep the name of their own binding, in the reads and in the filters.
#[tokio::test(flavor = "multi_thread")]
async fn each_owner_keeps_the_name_of_its_own_binding() {
    let world = World::start().await;
    world
        .sync(1, "o", &[SHARED_APP, ("policies", 7, &[1])])
        .await;
    world.sync(1, "p", &[("site", 2, &[9])]).await;
    world.register(FORMER, "1.0").await;
    world.bind(FORMER).await;
    world
        .sync(2, "o", &[SHARED_APP, ("governance", 7, &[1])])
        .await;
    world
        .change_binding("/v1/policy-bindings", "p", CURRENT)
        .await;

    for (repository, name) in [("github.com/o/app", FORMER), ("github.com/p/site", CURRENT)] {
        let read = world
            .read(
                format!("/v1/repositories/policy?repository={repository}"),
                NEWCOMER,
            )
            .await;
        assert_eq!(read["sets"][0]["minimum"]["policy"]["source"], name);
        for filter in [
            format!("policy_source={name}&policy_path=.&policy_ref=refs/heads/main&assignment=0"),
            format!("class_source={name}&class_path=.&class_ref=refs/heads/main&class_id=every"),
        ] {
            let overview = world
                .read(format!("/v1/repositories/overview?{filter}"), NEWCOMER)
                .await;
            let listed: Vec<String> = overview["repositories"]
                .as_array()
                .expect("the repositories")
                .iter()
                .map(|entry| text(&entry["repository"]))
                .collect();
            assert_eq!(listed, [repository], "{filter}");
        }
    }
}

// @verifies REQ-0191, REQ-0188: a policy bound under the new name of its repository before the sync and unbound under the former one stays bound when the sync joins both.
#[tokio::test(flavor = "multi_thread")]
async fn a_policy_bound_anew_before_the_sync_of_a_rename_stays_bound() {
    let world = World::start().await;
    world.sync(1, "o", &[APP, ("policies", 7, &[1])]).await;
    world.register(FORMER, "1.0").await;
    world.bind(FORMER).await;
    world.bind(CURRENT).await;
    world.unbind(FORMER).await;
    assert_eq!(world.required().await, None);

    world.sync(2, "o", &[APP, ("governance", 7, &[1])]).await;

    assert_eq!(world.required().await, Some(pair(CURRENT, "1.0")));
    assert_eq!(world.bindings(READER).await, [not_deleted(CURRENT)]);
}
