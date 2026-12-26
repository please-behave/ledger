mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod policy_states;
    pub mod postgres;
    pub mod rebuilt_current_state;
}

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use ledger::config::OverviewConfig;
use ledger::{backfill, http, repository_days};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use support::policy_states::without_state;
use support::rebuilt_current_state::rebuild_current_state;
use tokio::net::TcpListener;

const POLICY: &str = "github.com/governance/policies";
const SETS: &str = "github.com/standards/sets";
const REF: &str = "refs/heads/main";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const VIEWER: i64 = 1;
const STRANGER: i64 = 2;
const ADMINISTRATOR: i64 = 5;

struct World {
    pool: PgPool,
    address: SocketAddr,
    syncs: i64,
    _database: support::migrated::TestDatabase,
}

fn today() -> NaiveDate {
    Utc::now().date_naive()
}

/// The day `offset` days from today.
fn day(offset: i64) -> NaiveDate {
    today() + TimeDelta::days(offset)
}

/// The time `hour` o'clock UTC on the day `offset` days from today.
fn at(offset: i64, hour: u32) -> DateTime<Utc> {
    day(offset)
        .and_hms_opt(hour, 0, 0)
        .expect("a valid hour")
        .and_utc()
}

fn set(id: &str) -> Value {
    json!({ "source": SETS, "path": "sets", "id": id })
}

impl World {
    async fn start() -> Self {
        let database = migrated_postgres().await;
        let pool = migrated_pool(&database).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        Self {
            pool,
            address,
            syncs: 0,
            _database: database,
        }
    }

    /// A sync of the whole owner, with the viewers listed on each repository and the properties.
    async fn sync(&mut self, owner: &str, repositories: &[(&str, &[i64], Value)]) {
        self.syncs += 1;
        let completed_at = sync_now() - TimeDelta::hours(1) + TimeDelta::seconds(self.syncs);
        let entries: Vec<Value> = repositories
            .iter()
            .map(|(name, viewers, properties)| {
                let mut users: Vec<Value> = viewers
                    .iter()
                    .map(|viewer| user(*viewer, "pull", false))
                    .collect();
                users.push(user(ADMINISTRATOR, "admin", true));
                let mut entry = inventory_entry(name, false, &access("all", completed_at, &users));
                entry["properties"] = properties.clone();
                entry
            })
            .collect();
        let mut body = sync_body(&format!("{owner}/*"), completed_at, &entries, &[]);
        body["owner_administrators"] =
            json!({ "coverage": "known", "read_at": completed_at, "users": [ADMINISTRATOR] });
        let (status, receipt) = post_sync_body(self.address, &body).await;
        assert_eq!(status, 204, "{receipt}");
    }

    async fn submit(&self, route: &'static str, body: Value) {
        let address = self.address;
        let (status, body) =
            tokio::task::spawn_blocking(move || post(address, route, &body.to_string()))
                .await
                .expect("write completes");
        assert!(
            status == 200 || status == 201 || status == 204,
            "{status} {body}"
        );
    }

    async fn register(&self, version: &str, document: Value) {
        let mut document = document;
        document["kind"] = json!("please-behave/policy");
        document["format"] = json!(2);
        document["version"] = json!(version);
        self.submit(
            "/v1/policy-registrations",
            json!({
                "sender": POLICY, "ref": REF,
                "policies": [{
                    "source": POLICY, "path": ".", "version": version, "commit": COMMIT,
                    "document": document
                }]
            }),
        )
        .await;
    }

    async fn bind(&self) {
        self.bind_owner("acme").await;
    }

    async fn bind_owner(&self, owner: &str) {
        self.submit(
            "/v1/policy-bindings",
            json!({
                "sender": "cockpit",
                "owner": { "platform": "github", "host": "github.com", "owner": owner },
                "policy": { "source": POLICY, "path": ".", "ref": REF },
                "actor": ADMINISTRATOR.to_string(), "actor_name": "Ada"
            }),
        )
        .await;
    }

    /// Moves the time of the stored rows that `filter` selects in `table`, as if they had been
    /// written then.
    async fn backdate(&self, table: &str, column: &str, filter: &str, time: DateTime<Utc>) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update {table} set {column} = $1 where {filter}"
        )))
        .bind(time)
        .execute(&self.pool)
        .await
        .expect("backdate the rows");
    }

    async fn status(&self, repository: &str, outcome: &str, from: DateTime<Utc>) {
        self.interval(repository, None, outcome, from, false).await;
    }

    async fn outcome(&self, repository: &str, rule_set: &str, outcome: &str, from: DateTime<Utc>) {
        self.interval(repository, Some(rule_set), outcome, from, false)
            .await;
    }

    async fn interval(
        &self,
        repository: &str,
        rule_set: Option<&str>,
        outcome: &str,
        valid_from: DateTime<Utc>,
        forecast: bool,
    ) {
        sqlx::query(
            "insert into repository_state_intervals
                 (repository_id, dimension, rule_set_source, rule_set_path, rule_set_id, outcome,
                  valid_from, forecast)
             values (identify_repository($1), case when $2::text is null then 'status' else 'rule_set' end,
                     case when $2::text is null then null else $3 end,
                     case when $2::text is null then null else 'sets' end, $2, $4, $5, $6)",
        )
        .bind(format!("github.com/{repository}"))
        .bind(rule_set)
        .bind(SETS)
        .bind(outcome)
        .bind(valid_from)
        .bind(forecast)
        .execute(&self.pool)
        .await
        .expect("record the interval");
    }

    async fn monitoring(&self, repository: &str, mode: Option<&str>, occurred_at: DateTime<Utc>) {
        sqlx::query(
            "insert into repository_monitoring_events
                 (repository_id, repository, event, mode, note, actor_id, actor_name, occurred_at)
             values (identify_repository($1), $1, case when $2::text is null then 'clear' else 'set' end, $2,
                     case when $2::text is null then null else 'Migrating to the new CI.' end,
                     '5', 'Ada', $3)",
        )
        .bind(format!("github.com/{repository}"))
        .bind(mode)
        .bind(occurred_at)
        .execute(&self.pool)
        .await
        .expect("record the monitoring event");
    }

    async fn read_as(&self, viewer: i64, path: String) -> (u16, Value) {
        let address = self.address;
        let viewer = viewer.to_string();
        let (status, body) = tokio::task::spawn_blocking(move || {
            get_as(address, &path, &[("X-Viewer-Id", viewer.as_str())])
        })
        .await
        .expect("the read finishes");
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    async fn report(&self, report: &str, query: &str) -> Value {
        let (status, body) = self
            .read_as(VIEWER, format!("/v1/reports/{report}?{query}"))
            .await;
        assert_eq!(status, 200, "{report}?{query}: {body}");
        let schema = match report {
            "compliance" => "compliance-report",
            "violations" => "violation-report",
            "exemptions" => "exemption-report",
            "point-in-time" => "point-in-time-report",
            other => &format!("{other}-report"),
        };
        let errors: Vec<String> = validator(schema)
            .iter_errors(&body)
            .map(|error| error.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:?}: {body}");
        without_state(body)
    }

    async fn status_of(&self, report: &str, query: &str) -> u16 {
        self.read_as(VIEWER, format!("/v1/reports/{report}?{query}"))
            .await
            .0
    }
}

const SCHEMAS: &str = "https://ledger.example";

/// The validator of a read schema, with every contract schema it may reference.
fn validator(name: &str) -> jsonschema::Validator {
    let contracts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("why/contracts");
    let load = |path: &std::path::Path| -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("a schema")).expect("JSON")
    };
    let mut registry = jsonschema::Registry::new();
    for api in ["read", "ingest"] {
        for entry in std::fs::read_dir(contracts.join(api)).expect("the contracts") {
            let path = entry.expect("an entry").path();
            let file = path
                .file_name()
                .and_then(|file| file.to_str())
                .expect("a name");
            if file.ends_with(".schema.json") {
                registry = registry
                    .add(format!("{SCHEMAS}/{api}/{file}"), load(&path))
                    .expect("a resource");
            }
        }
    }
    let registry = registry.prepare().expect("the registry");
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .with_base_uri(format!("{SCHEMAS}/read/{name}.schema.json"))
        .with_registry(&registry)
        .build(&load(&contracts.join(format!("read/{name}.schema.json"))))
        .expect("the schema")
}

fn period(first: i64, last: i64) -> String {
    format!("from={}&to={}", day(first), day(last))
}

const ACME: &str = "platform=github&host=github.com&owner=acme";

/// The values of one count of each day of a report.
fn series(days: &Value, group: &str, count: &str) -> Vec<i64> {
    days.as_array()
        .expect("days")
        .iter()
        .map(|day| {
            let value = if group.is_empty() {
                &day[count]
            } else {
                &day[group][count]
            };
            value.as_i64().expect("a count")
        })
        .collect()
}

async fn compliance_world() -> World {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({})),
                ("b", &[VIEWER], json!({})),
                ("hidden", &[STRANGER], json!({})),
            ],
        )
        .await;
    let completed_at = sync_now();
    let viewer = access("all", completed_at, &[user(VIEWER, "pull", false)]);
    post_sync(
        world.address,
        "other/*",
        completed_at,
        &[inventory_entry("c", false, &viewer)],
        &[],
    )
    .await;
    world.status("acme/a", "current:PASS", at(-20, 10)).await;
    world.status("acme/a", "pending:FAIL", at(-7, 12)).await;
    world.status("acme/b", "never_integrated", at(-7, 8)).await;
    world
        .status("acme/hidden", "current:PASS", at(-20, 10))
        .await;
    world.outcome("acme/a", "s1", "met", at(-20, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-8, 10)).await;
    world.outcome("acme/a", "s1", "met", at(-8, 11)).await;
    world.outcome("acme/a", "s1", "failing", at(-6, 9)).await;
    world.outcome("acme/a", "s2", "met", at(-20, 10)).await;
    world
        .interval("acme/a", Some("s2"), "outdated", at(-9, 0), true)
        .await;
    world
        .outcome("acme/a", "s2", "not_required", at(-6, 9))
        .await;
    world
        .outcome("acme/hidden", "s1", "failing", at(-20, 10))
        .await;
    world.outcome("other/c", "s1", "failing", at(-30, 10)).await;
    world.monitoring("acme/a", Some("lenient"), at(-9, 6)).await;
    world.monitoring("acme/a", None, at(-6, 6)).await;
    world
}

// @verifies REQ-0130, REQ-0131: each day counts the intervals in force at its end over the visible repositories, a passed forecast included, and the days before a repository's history as without history.
#[tokio::test]
async fn the_compliance_report_counts_each_day_at_its_end() {
    let world = compliance_world().await;
    let report = world
        .report("compliance", &format!("{ACME}&{}", period(-10, -5)))
        .await;

    assert_eq!(
        report["repositories"], 2,
        "the hidden repository is not counted"
    );
    let days = &report["days"];
    assert_eq!(
        days.as_array().expect("days").first().expect("a day")["date"],
        day(-10).to_string()
    );
    assert_eq!(series(days, "", "without_history"), [1, 1, 1, 0, 0, 0]);
    assert_eq!(series(days, "statuses", "current"), [1, 1, 1, 0, 0, 0]);
    assert_eq!(series(days, "statuses", "pending"), [0, 0, 0, 1, 1, 1]);
    assert_eq!(
        series(days, "statuses", "never_integrated"),
        [0, 0, 0, 1, 1, 1]
    );
    assert_eq!(series(days, "verdicts", "pass"), [1, 1, 1, 0, 0, 0]);
    assert_eq!(series(days, "verdicts", "fail"), [0, 0, 0, 1, 1, 1]);
    assert_eq!(
        series(days, "outcomes", "met"),
        [2, 1, 1, 1, 0, 0],
        "a failure replaced on the day it began counts on no day"
    );
    assert_eq!(
        series(days, "outcomes", "outdated"),
        [0, 1, 1, 1, 0, 0],
        "a forecast that has begun counts, a Rule Set no longer required does not"
    );
    assert_eq!(series(days, "outcomes", "failing"), [0, 0, 0, 0, 1, 1]);
    assert_eq!(series(days, "monitoring", "lenient"), [0, 1, 1, 1, 0, 0]);
    let owners = report["owners"].as_array().expect("owners");
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0]["owner"], "acme");
    assert_eq!(owners[0]["days"], report["days"]);
}

// @verifies REQ-0130, REQ-0131: a Rule Set scope counts only that Rule Set over the repositories that required it, per owner.
#[tokio::test]
async fn the_compliance_report_of_a_rule_set_counts_it_per_owner() {
    let world = compliance_world().await;
    let report = world
        .report(
            "compliance",
            &format!(
                "rule_set_source={SETS}&rule_set_path=sets&rule_set_id=s1&{}",
                period(-10, -5)
            ),
        )
        .await;

    assert_eq!(report["repositories"], 2);
    let days = &report["days"];
    assert_eq!(series(days, "outcomes", "met"), [1, 1, 1, 1, 0, 0]);
    assert_eq!(series(days, "outcomes", "failing"), [1, 1, 1, 1, 2, 2]);
    assert_eq!(series(days, "outcomes", "outdated"), [0; 6]);
    assert_eq!(
        series(days, "", "without_history"),
        [1, 1, 1, 1, 1, 1],
        "the other owner's repository has no recorded status before today"
    );
    let owners: Vec<&str> = report["owners"]
        .as_array()
        .expect("owners")
        .iter()
        .map(|owner| owner["owner"].as_str().expect("owner"))
        .collect();
    assert_eq!(owners, ["acme", "other"]);

    let single = world
        .report(
            "compliance",
            &format!("repository=GitHub.com/Acme/A&{}", period(-5, -5)),
        )
        .await;
    assert_eq!(single["repositories"], 1);
    assert_eq!(series(&single["days"], "outcomes", "failing"), [1]);
}

/// A repository of a sync with the viewers listed on it and their permissions, and whether its
/// access was read too long ago to count; a stale repository is public, so that the viewer still
/// sees it.
struct Listed<'a> {
    name: &'a str,
    viewers: &'a [(i64, &'a str)],
    stale: bool,
}

async fn sync_listed(world: &World, owner: &str, repositories: &[Listed<'_>]) {
    let completed_at = sync_now();
    let entries: Vec<Value> = repositories
        .iter()
        .map(|listed| {
            let users: Vec<Value> = listed
                .viewers
                .iter()
                .map(|(viewer, permission)| user(*viewer, permission, *permission == "admin"))
                .collect();
            let read_at = if listed.stale {
                completed_at - TimeDelta::days(3)
            } else {
                completed_at
            };
            let mut entry = inventory_entry(listed.name, false, &access("all", read_at, &users));
            entry["public"] = json!(listed.stale);
            entry
        })
        .collect();
    post_sync(
        world.address,
        &format!("{owner}/*"),
        completed_at,
        &entries,
        &[],
    )
    .await;
}

/// Repositories of two owners with every permission of the viewer, one with stale access, one the
/// viewer does not see and one of an owner the viewer sees nothing of. Each began its history ten
/// days ago, and the Rule Set of `acme/a`, `other/c` and `secret/x` is failing.
async fn selection_world() -> World {
    let world = World::start().await;
    let listed = |name, viewers, stale| Listed {
        name,
        viewers,
        stale,
    };
    sync_listed(
        &world,
        "acme",
        &[
            listed("a", &[(VIEWER, "push")], false),
            listed("b", &[(VIEWER, "pull")], false),
            listed("s", &[(VIEWER, "push")], true),
            listed("hidden", &[(STRANGER, "push")], false),
        ],
    )
    .await;
    sync_listed(
        &world,
        "other",
        &[
            listed("c", &[(VIEWER, "maintain")], false),
            listed("d", &[(VIEWER, "admin")], false),
            listed("e", &[(VIEWER, "triage")], false),
        ],
    )
    .await;
    sync_listed(
        &world,
        "secret",
        &[listed("x", &[(STRANGER, "admin")], false)],
    )
    .await;
    for repository in [
        "acme/a",
        "acme/b",
        "acme/s",
        "acme/hidden",
        "other/c",
        "other/d",
        "other/e",
        "secret/x",
    ] {
        world.status(repository, "current:PASS", at(-10, 10)).await;
        let outcome = if ["acme/a", "other/c", "secret/x"].contains(&repository) {
            "failing"
        } else {
            "met"
        };
        world
            .outcome(repository, "base", outcome, at(-10, 10))
            .await;
    }
    world
}

/// The owners of a compliance report with the number of their repositories in scope.
fn owner_counts(report: &Value) -> Vec<(String, i64)> {
    report["owners"]
        .as_array()
        .expect("owners")
        .iter()
        .map(|owner| {
            (
                owner["owner"].as_str().expect("owner").to_owned(),
                owner["repositories"].as_i64().expect("repositories"),
            )
        })
        .collect()
}

/// The repositories of a violation report.
fn violating(report: &Value) -> Vec<&str> {
    let mut repositories: Vec<&str> = report["violations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|violation| violation["repository"].as_str().expect("repository"))
        .collect();
    repositories.sort_unstable();
    repositories
}

// @verifies REQ-0130, REQ-0131: every visible repository of every owner is in scope of `all=true`, summed and broken down per owner, and an invisible one is not.
#[tokio::test]
async fn a_report_selects_every_visible_repository() {
    let world = selection_world().await;
    let report = world
        .report("compliance", &format!("all=true&{}", period(-5, -1)))
        .await;
    assert_eq!(report["repositories"], 6);
    assert_eq!(
        owner_counts(&report),
        [("acme".to_owned(), 3), ("other".to_owned(), 3)]
    );
    assert_eq!(series(&report["days"], "outcomes", "failing"), [2; 5]);
    assert_eq!(series(&report["days"], "outcomes", "met"), [4; 5]);
    assert_eq!(report["recorded_since"], json!(day(-10)));

    let organization = world
        .report("compliance", &format!("{ACME}&{}", period(-5, -1)))
        .await;
    assert_eq!(organization["repositories"], 3);
    assert_eq!(owner_counts(&organization), [("acme".to_owned(), 3)]);
    assert_eq!(series(&organization["days"], "outcomes", "failing"), [1; 5]);
}

// @verifies REQ-0130, REQ-0131: `mine=true` selects the visible repositories on which fresh stored access lists the viewer with push, maintain or admin, across owners or of one owner with the organization filter.
#[tokio::test]
async fn a_report_selects_the_repositories_the_viewer_can_push_to() {
    let world = selection_world().await;
    let mine = world
        .report("compliance", &format!("mine=true&{}", period(-5, -1)))
        .await;
    assert_eq!(
        mine["repositories"], 3,
        "a, c and d, not b, e or the stale s"
    );
    assert_eq!(
        owner_counts(&mine),
        [("acme".to_owned(), 1), ("other".to_owned(), 2)]
    );
    assert_eq!(series(&mine["days"], "outcomes", "failing"), [2; 5]);

    let acme = world
        .report(
            "compliance",
            &format!("{ACME}&mine=true&{}", period(-5, -1)),
        )
        .await;
    assert_eq!(acme["repositories"], 1);
    assert_eq!(owner_counts(&acme), [("acme".to_owned(), 1)]);
}

// @verifies REQ-0130, REQ-0131, REQ-0132, REQ-0133, REQ-0135, REQ-0136, REQ-0137: each report over a period accepts the selection of every visible repository and of the viewer's.
#[tokio::test]
async fn every_report_over_a_period_takes_a_selection() {
    let world = selection_world().await;
    for selection in ["all=true", "mine=true"] {
        let query = format!("{selection}&{}", period(-5, -1));
        let repositories = if selection == "all=true" { 6 } else { 3 };
        let violations = world.report("violations", &query).await;
        assert_eq!(violations["repositories"], repositories);
        assert_eq!(
            violating(&violations),
            ["github.com/acme/a", "github.com/other/c"]
        );
        for report in [
            "exemptions",
            "rule-effectiveness",
            "hook-friction",
            "hook-coverage",
        ] {
            assert_eq!(
                world.report(report, &query).await["repositories"],
                repositories,
                "{report}?{query}"
            );
        }
    }
}

/// A repository of a sync that the viewer sees with `permission`, a fork or archived as given, with
/// its custom properties or, for null, with none stored.
struct Classified<'a> {
    name: &'a str,
    permission: &'a str,
    fork: bool,
    archived: bool,
    properties: Value,
}

async fn sync_classified(world: &World, owner: &str, repositories: &[Classified<'_>]) {
    let completed_at = sync_now();
    let entries: Vec<Value> = repositories
        .iter()
        .map(|repository| {
            let viewer = if repository.permission.is_empty() {
                user(STRANGER, "admin", true)
            } else {
                user(VIEWER, repository.permission, false)
            };
            let mut entry = inventory_entry(
                repository.name,
                repository.archived,
                &access("all", completed_at, &[viewer]),
            );
            entry["fork"] = json!(repository.fork);
            if !repository.properties.is_null() {
                entry["properties"] = repository.properties.clone();
            }
            entry
        })
        .collect();
    let mut body = sync_body(&format!("{owner}/*"), completed_at, &entries, &[]);
    body["owner_administrators"] =
        json!({ "coverage": "known", "read_at": completed_at, "users": [ADMINISTRATOR] });
    let (status, receipt) = post_sync_body(world.address, &body).await;
    assert_eq!(status, 204, "{receipt}");
}

/// Two owners that bind the policy and one that does not, with repositories of every kind of class
/// membership and property value. The viewer can push to `acme/a` and `other/h` and does not see
/// `acme/hidden`; the Rule Set of `acme/a` and `other/h` is failing.
async fn class_world() -> World {
    let world = World::start().await;
    let repository = |name, permission, fork, archived, properties| Classified {
        name,
        permission,
        fork,
        archived,
        properties,
    };
    let gold = || json!({ "tier": "gold" });
    sync_classified(
        &world,
        "acme",
        &[
            repository("a", "push", false, false, gold()),
            repository("b", "pull", false, false, json!({ "tier": "silver" })),
            repository("fork", "pull", true, false, gold()),
            repository("old", "pull", false, true, gold()),
            repository("unknown", "pull", false, false, Value::Null),
            repository("hidden", "", false, false, gold()),
        ],
    )
    .await;
    sync_classified(
        &world,
        "other",
        &[
            repository(
                "g",
                "pull",
                false,
                false,
                json!({ "tier": ["silver", "gold"] }),
            ),
            repository("h", "push", false, false, json!({ "tier": "Gold" })),
        ],
    )
    .await;
    sync_classified(
        &world,
        "lone",
        &[repository("l", "pull", false, false, gold())],
    )
    .await;
    world
        .register(
            "1.0",
            json!({
                "classes": {
                    "everyone": { "type": "all" },
                    "gold": { "type": "attribute", "name": "tier", "values": ["gold"] },
                    "listed": {
                        "type": "repositories",
                        "repositories": ["github.com/acme/fork", "github.com/other/g"]
                    }
                },
                "assignments": [
                    { "rule_set": set("base"), "classes": ["everyone", "listed"],
                      "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" }] }
                ]
            }),
        )
        .await;
    world.bind_owner("acme").await;
    world.bind_owner("other").await;
    for repository in ["acme/a", "acme/b", "other/g", "other/h", "lone/l"] {
        let outcome = if ["acme/a", "other/h"].contains(&repository) {
            "failing"
        } else {
            "met"
        };
        world
            .outcome(repository, "base", outcome, at(-10, 10))
            .await;
    }
    world
}

fn class(id: &str) -> String {
    format!("class_source={POLICY}&class_path=.&class_ref={REF}&class_id={id}")
}

// @verifies REQ-0130: a class of a policy selects the visible members of the class in the repositories of every owner that binds the policy, an `all` class without forks, a list class with them, and no archived repository or one with unknown properties; a property selects the visible repositories whose known value is or contains the value exactly.
#[tokio::test]
async fn a_report_selects_a_class_or_a_custom_property() {
    let world = class_world().await;
    let count = |filter: String| {
        let world = &world;
        async move {
            world
                .report("compliance", &format!("{filter}&{}", period(-5, -1)))
                .await["repositories"]
                .as_i64()
                .expect("repositories")
        }
    };
    assert_eq!(count(class("everyone")).await, 5, "a, b, unknown, g and h");
    assert_eq!(
        count(class("gold")).await,
        2,
        "a and the list of g, not h by case"
    );
    assert_eq!(count(class("listed")).await, 2, "the fork and g");
    assert_eq!(count(class("missing")).await, 0);
    assert_eq!(
        count(format!(
            "class_source={POLICY}&class_path=other&class_ref={REF}&class_id=everyone"
        ))
        .await,
        0,
        "a policy no owner binds"
    );
    assert_eq!(
        count("property=tier&value=gold".to_owned()).await,
        4,
        "a, the fork, g's list and the unbound l, without the archived old"
    );
    assert_eq!(
        count("property=tier&value=gold&include_archived=true".to_owned()).await,
        5,
        "and the archived old"
    );
    assert_eq!(count("property=tier&value=Gold".to_owned()).await, 1);
    assert_eq!(count("property=team&value=gold".to_owned()).await, 0);

    assert_eq!(count(format!("{}&{ACME}", class("everyone"))).await, 3);
    assert_eq!(count(format!("{}&mine=true", class("everyone"))).await, 2);
    assert_eq!(
        count(format!("{}&property=tier&value=gold", class("everyone"))).await,
        2,
        "a and g"
    );
    assert_eq!(
        count("property=tier&value=gold&platform=github&host=github.com&owner=other".to_owned())
            .await,
        1
    );
    assert_eq!(
        count("property=tier&value=gold&mine=true".to_owned()).await,
        1
    );
}

// @verifies REQ-0130, REQ-0131, REQ-0132, REQ-0133, REQ-0135, REQ-0136, REQ-0137: each report over a period accepts a class or property selection.
#[tokio::test]
async fn every_report_over_a_period_takes_a_class_or_property() {
    let world = class_world().await;
    for (filter, repositories, failing) in [
        (
            class("everyone"),
            5,
            vec!["github.com/acme/a", "github.com/other/h"],
        ),
        (
            "property=tier&value=gold".to_owned(),
            4,
            vec!["github.com/acme/a"],
        ),
        (
            "property=tier&value=gold&include_archived=true".to_owned(),
            5,
            vec!["github.com/acme/a"],
        ),
    ] {
        let query = format!("{filter}&{}", period(-5, -1));
        let violations = world.report("violations", &query).await;
        assert_eq!(violations["repositories"], repositories, "{query}");
        assert_eq!(violating(&violations), failing, "{query}");
        for report in [
            "compliance",
            "exemptions",
            "rule-effectiveness",
            "hook-friction",
            "hook-coverage",
        ] {
            assert_eq!(
                world.report(report, &query).await["repositories"],
                repositories,
                "{report}?{query}"
            );
        }
    }
}

impl World {
    /// The report read from the kept end-of-day state and the same report read from the state
    /// intervals, as while the backfill of the kept state is not complete.
    async fn kept_and_intervals(&self, report: &str, query: &str) -> (Value, Value) {
        let kept = self.report(report, query).await;
        self.complete_day_backfill(false).await;
        let intervals = self.report(report, query).await;
        self.complete_day_backfill(true).await;
        (kept, intervals)
    }

    async fn complete_day_backfill(&self, complete: bool) {
        sqlx::query(
            "update backfills set completed_at = case when $1 then now() end
             where name = 'repository-days'",
        )
        .bind(complete)
        .execute(&self.pool)
        .await
        .expect("record the backfill of the kept state");
    }

    async fn close(&self, now: DateTime<Utc>) {
        assert!(
            repository_days::close_at(&self.pool, now)
                .await
                .expect("close the days")
        );
    }

    async fn backfill(&self) -> bool {
        backfill::run_pending(&self.pool, &OverviewConfig::default())
            .await
            .expect("backfill")
    }
}

/// The class world with changes within a day, forecasts, Rule Sets no longer required, monitoring
/// changes and a repository without a status, whose backfills except the kept end-of-day state ran.
async fn day_world() -> World {
    let world = class_world().await;
    assert!(!world.backfill().await, "the kept state waits for a close");
    world.status("acme/a", "current:PASS", at(-12, 10)).await;
    world.status("acme/a", "current:FAIL", at(-5, 9)).await;
    world.status("acme/a", "current:PASS", at(-5, 15)).await;
    world
        .interval("acme/a", None, "overdue:FAIL", at(-2, 0), true)
        .await;
    world.status("acme/b", "never_integrated", at(-8, 8)).await;
    world.status("other/g", "pending:ERROR", at(-6, 3)).await;
    world.outcome("acme/a", "extra", "met", at(-12, 10)).await;
    world.outcome("acme/a", "extra", "waived", at(-3, 10)).await;
    world
        .outcome("acme/a", "extra", "not_required", at(-1, 5))
        .await;
    world
        .interval("other/g", Some("base"), "outdated", at(-4, 0), true)
        .await;
    world.monitoring("acme/a", Some("lenient"), at(-9, 6)).await;
    world.monitoring("acme/a", None, at(-2, 6)).await;
    world
        .monitoring("other/g", Some("ignored"), at(-7, 1))
        .await;
    world
}

const DAY_QUERIES: [&str; 5] = [
    "all=true",
    "platform=github&host=github.com&owner=acme",
    "mine=true",
    "class_source=github.com/governance/policies&class_path=.&class_ref=refs/heads/main&class_id=everyone",
    "property=tier&value=gold",
];

const DAY_PERIODS: [(i64, i64); 5] = [(-15, 0), (-6, -2), (-3, 0), (-1, -1), (0, 0)];

/// Every query of a repository set over every period reads the same from the kept state as from
/// the intervals.
async fn assert_kept_equals_intervals(world: &World, when: &str) {
    for query in DAY_QUERIES {
        for (first, last) in DAY_PERIODS {
            let query = format!("{query}&{}", period(first, last));
            let (kept, intervals) = world.kept_and_intervals("compliance", &query).await;
            assert_eq!(kept, intervals, "{when}: {query}");
        }
    }
}

// @verifies REQ-0131: for every scope that is a set of repositories, the report from the kept end-of-day state equals the report from the intervals, before and after the backfill completes and across the close of a day, and reads the kept rows once the backfill is complete.
#[tokio::test]
async fn the_compliance_report_reads_the_kept_days_as_the_intervals_count_them() {
    let world = day_world().await;
    world.close(Utc::now() - TimeDelta::days(3)).await;
    let before = world
        .report("compliance", &format!("{ACME}&{}", period(-15, 0)))
        .await;
    assert!(world.backfill().await);
    assert_eq!(
        world
            .report("compliance", &format!("{ACME}&{}", period(-15, 0)))
            .await,
        before,
        "the backfill changes no count"
    );

    assert_kept_equals_intervals(&world, "four days closed before today").await;
    world.close(Utc::now()).await;
    assert_kept_equals_intervals(&world, "every day before today closed").await;

    sqlx::query("delete from repository_days where repository_id = (select repository_id from repository_names where name = 'github.com/acme/a')")
        .execute(&world.pool)
        .await
        .expect("forget the kept days of one repository");
    let query = format!("{ACME}&{}", period(-6, -2));
    let (kept, intervals) = world.kept_and_intervals("compliance", &query).await;
    assert_ne!(kept, intervals, "the report reads the kept rows");
}

// @verifies REQ-0131: today's counts follow a change of the status, a Rule Set and the monitoring mode made today, and policy and Rule Set scopes read the intervals.
#[tokio::test]
async fn the_compliance_report_follows_todays_changes_and_keeps_other_scopes() {
    let world = day_world().await;
    world.close(Utc::now()).await;
    assert!(world.backfill().await);
    let query = format!("all=true&{}", period(-1, 0));
    let unchanged = world.report("compliance", &query).await;
    let now = Utc::now() + TimeDelta::milliseconds(10);
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    world.status("acme/b", "current:PASS", now).await;
    world.outcome("other/g", "base", "failing", now).await;
    world.monitoring("other/h", Some("lenient"), now).await;
    world.monitoring("other/g", None, now).await;

    let (kept, intervals) = world.kept_and_intervals("compliance", &query).await;
    assert_eq!(kept, intervals);
    let (before, after) = (&unchanged["days"][1], &kept["days"][1]);
    assert_eq!(
        after["statuses"]["current"],
        before["statuses"]["current"].as_i64().expect("a count") + 1
    );
    assert_eq!(
        after["outcomes"]["failing"],
        before["outcomes"]["failing"].as_i64().expect("a count") + 1
    );
    assert_eq!(after["monitoring"]["lenient"], 1);
    assert_eq!(after["monitoring"]["ignored"], 0);
    assert_eq!(
        kept["days"][0], unchanged["days"][0],
        "yesterday stays closed"
    );

    for scope in [
        format!("policy_source={POLICY}&policy_path=.&policy_ref={REF}"),
        format!("rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base"),
    ] {
        let query = format!("{scope}&{}", period(-15, 0));
        let (kept, intervals) = world.kept_and_intervals("compliance", &query).await;
        assert_eq!(kept, intervals, "{query}");
    }
}

/// One repository of `acme` per branch of the mapping of REQ-0144, with its status, whether its
/// Rule Set is failing, its monitoring mode and the state it is in from three days ago on.
type Branch = (
    &'static str,
    Option<&'static str>,
    bool,
    Option<&'static str>,
    Option<&'static str>,
);

const BRANCHES: [Branch; 11] = [
    (
        "ignored",
        Some("current:FAIL"),
        true,
        Some("ignored"),
        Some("exempt"),
    ),
    (
        "lenient-unmet",
        Some("current:PASS"),
        true,
        Some("lenient"),
        Some("to_fix"),
    ),
    (
        "lenient-failed",
        Some("current:FAIL"),
        false,
        Some("lenient"),
        Some("to_fix"),
    ),
    (
        "lenient-overdue",
        Some("overdue:PASS"),
        false,
        Some("lenient"),
        Some("in_order"),
    ),
    (
        "lenient-fresh",
        Some("never_integrated"),
        false,
        Some("lenient"),
        Some("not_checked"),
    ),
    (
        "overdue-failed",
        Some("overdue:FAIL"),
        false,
        None,
        Some("to_fix"),
    ),
    (
        "overdue",
        Some("overdue:PASS"),
        false,
        None,
        Some("not_checked"),
    ),
    (
        "fresh",
        Some("never_integrated"),
        false,
        None,
        Some("not_checked"),
    ),
    (
        "pending-passed",
        Some("pending:PASS"),
        false,
        None,
        Some("in_order"),
    ),
    ("plain", Some("current:PASS"), false, None, Some("in_order")),
    ("none", None, false, Some("lenient"), None),
];

// @verifies REQ-0144: each day of a repository set counts the repositories with history by their state in the order of the mapping, equal from the kept rows and from the intervals, summing to the repositories with history, and policy and Rule Set scopes carry no states.
#[tokio::test]
async fn the_compliance_report_counts_the_four_repository_states() {
    let mut world = World::start().await;
    let names: Vec<(&str, &[i64], Value)> = BRANCHES
        .iter()
        .map(|(name, ..)| (*name, &[VIEWER][..], json!({})))
        .collect();
    world.sync("acme", &names).await;
    assert!(!world.backfill().await, "the kept state waits for a close");
    for (name, status, failing, mode, _) in BRANCHES {
        let repository = format!("acme/{name}");
        if let Some(status) = status {
            world.status(&repository, status, at(-3, 10)).await;
        }
        let outcome = if failing { "failing" } else { "met" };
        world
            .outcome(&repository, "base", outcome, at(-3, 10))
            .await;
        if let Some(mode) = mode {
            world.monitoring(&repository, Some(mode), at(-3, 10)).await;
        }
    }
    world.close(Utc::now()).await;
    assert!(world.backfill().await);

    let count = |state: &str| {
        BRANCHES
            .iter()
            .filter(|branch| branch.4 == Some(state))
            .count()
    };
    for query in [
        format!("{ACME}&{}", period(-4, 0)),
        format!(
            "repository=github.com/acme/lenient-overdue&{}",
            period(-4, 0)
        ),
    ] {
        let (kept, intervals) = world.kept_and_intervals("compliance", &query).await;
        assert_eq!(kept, intervals, "{query}");
        let days = kept["days"].as_array().expect("days");
        assert_eq!(
            days[0]["states"],
            json!({ "in_order": 0, "to_fix": 0, "not_checked": 0, "exempt": 0 })
        );
        for day in &days[1..] {
            let states = &day["states"];
            let sum: i64 = ["in_order", "to_fix", "not_checked", "exempt"]
                .iter()
                .map(|state| states[state].as_i64().expect("a count"))
                .sum();
            let statuses: i64 = day["statuses"]
                .as_object()
                .expect("statuses")
                .values()
                .map(|count| count.as_i64().expect("a count"))
                .sum();
            assert_eq!(sum, statuses, "{query}: {day}");
            assert_eq!(
                states["exempt"], day["monitoring"]["ignored"],
                "exempt counts exactly the ignored repositories: {query}: {day}"
            );
        }
        assert_eq!(kept["owners"][0]["days"], kept["days"], "{query}");
    }
    let (report, _) = world
        .kept_and_intervals("compliance", &format!("{ACME}&{}", period(-2, -2)))
        .await;
    let day = &report["days"][0];
    assert_eq!(
        day["states"],
        json!({
            "in_order": count("in_order"),
            "to_fix": count("to_fix"),
            "not_checked": count("not_checked"),
            "exempt": count("exempt"),
        })
    );
    assert_eq!(day["without_history"], 1, "none counts in no state");

    for scope in [
        format!("policy_source={POLICY}&policy_path=.&policy_ref={REF}"),
        format!("rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base"),
    ] {
        let report = world
            .report("compliance", &format!("{scope}&{}", period(-2, 0)))
            .await;
        assert!(report["days"][0].get("states").is_none(), "{scope}");
        assert!(
            report["owners"][0]["days"][0].get("states").is_none(),
            "{scope}"
        );
    }
}

// @verifies REQ-0130: the reports of the state intervals state the day of the earliest interval that has begun over the visible repositories in scope, also before the period, and per owner for the compliance report.
#[tokio::test]
async fn the_interval_reports_state_the_first_recorded_day() {
    let world = compliance_world().await;
    world
        .status("acme/hidden", "current:PASS", at(-50, 10))
        .await;
    let owner = format!("{ACME}&{}", period(-3, -1));
    let rule_set = format!(
        "rule_set_source={SETS}&rule_set_path=sets&rule_set_id=s1&{}",
        period(-3, -1)
    );
    for report in ["compliance", "violations", "exemptions"] {
        let acme = world.report(report, &owner).await;
        assert_eq!(acme["recorded_since"], json!(day(-20)), "{report}");
        let both = world.report(report, &rule_set).await;
        assert_eq!(both["recorded_since"], json!(day(-30)), "{report}");
        let bare = world
            .report(
                report,
                &format!("repository=github.com/acme/hidden&{}", period(-3, -1)),
            )
            .await;
        assert_eq!(bare["recorded_since"], Value::Null, "{report}: invisible");
    }
    let report = world.report("compliance", &rule_set).await;
    let per_owner: Vec<&Value> = report["owners"]
        .as_array()
        .expect("owners")
        .iter()
        .map(|owner| &owner["recorded_since"])
        .collect();
    assert_eq!(per_owner, [&json!(day(-20)), &json!(day(-30))]);
}

// @verifies REQ-0130: the reports of the rule results and the commit summaries state the day of their earliest first run, push or check over the visible repositories in scope, also before the period, and null without one.
#[tokio::test]
async fn the_aggregate_reports_state_the_first_recorded_day() {
    let world = hook_world().await;
    for (table, column) in [
        ("rule_result_totals", "first_run_at"),
        ("commit_summaries", "first_push_at"),
        ("commit_summaries", "first_check_at"),
    ] {
        world
            .backdate(
                table,
                column,
                "repository_id = (select id from repositories where name = 'github.com/acme/c')",
                at(-100, 9),
            )
            .await;
        world
            .backdate(
                table,
                column,
                "repository_id = (select id from repositories where name = 'github.com/acme/a')",
                at(-40, 9),
            )
            .await;
    }
    let owner = format!("{ACME}&{}", period(-3, -1));
    for (report, expected) in [
        ("rule-effectiveness", day(-40)),
        ("hook-friction", day(-40)),
        ("hook-coverage", day(-40)),
    ] {
        let body = world.report(report, &owner).await;
        assert_eq!(body["recorded_since"], json!(expected), "{report}");
    }
    let bare = format!("repository=github.com/acme/b&{}", period(-3, -1));
    for report in ["rule-effectiveness", "hook-friction"] {
        let body = world.report(report, &bare).await;
        assert_eq!(body["recorded_since"], Value::Null, "{report}: no record");
    }
    let hidden = format!("repository=github.com/acme/c&{}", period(-3, -1));
    for report in ["rule-effectiveness", "hook-friction", "hook-coverage"] {
        let body = world.report(report, &hidden).await;
        assert_eq!(body["recorded_since"], Value::Null, "{report}: invisible");
    }
}

// @verifies REQ-0130, REQ-0135, REQ-0136, REQ-0137: the scope, its class and property filters and the period are validated, the period is at most 400 days up to today, and an invisible scope reports no repositories.
#[tokio::test]
async fn a_report_takes_one_scope_and_a_bounded_period() {
    let world = compliance_world().await;
    let longest = world
        .report("compliance", &format!("{ACME}&{}", period(-399, 0)))
        .await;
    assert_eq!(longest["days"].as_array().expect("days").len(), 400);
    assert_eq!(
        series(&longest["days"], "statuses", "never_integrated")
            .last()
            .copied(),
        Some(2),
        "today counts the state now, which the platform sync recorded"
    );

    for report in [
        "compliance",
        "violations",
        "exemptions",
        "rule-effectiveness",
        "hook-friction",
        "hook-coverage",
    ] {
        for query in [
            format!("{ACME}&{}", period(-400, 0)),
            format!("{ACME}&{}", period(-1, 1)),
            format!("{ACME}&{}", period(-5, -6)),
            format!("{ACME}&from=2026-1-01&to={}", day(0)),
            format!("{ACME}&from={}", day(-1)),
            format!("{ACME}&{}&from={}", period(-2, -1), day(-2)),
            format!("{ACME}&repository=github.com/acme/a&{}", period(-2, -1)),
            format!("platform=github&host=github.com&{}", period(-2, -1)),
            format!("{ACME}&{}&limit=5", period(-2, -1)),
            period(-2, -1),
            format!(
                "policy_source={POLICY}&policy_path=.&policy_ref=main&{}",
                period(-2, -1)
            ),
            format!(
                "rule_set_source={SETS}&rule_set_path=sets&{}",
                period(-2, -1)
            ),
            format!("all=true&{ACME}&{}", period(-2, -1)),
            format!("all=true&mine=true&{}", period(-2, -1)),
            format!("all=true&repository=github.com/acme/a&{}", period(-2, -1)),
            format!("all=false&{}", period(-2, -1)),
            format!("all=1&{}", period(-2, -1)),
            format!("mine=false&{}", period(-2, -1)),
            format!("mine=TRUE&{}", period(-2, -1)),
            format!("mine=true&mine=true&{}", period(-2, -1)),
            format!("all=true&all=true&{}", period(-2, -1)),
            format!(
                "mine=true&platform=github&host=github.com&{}",
                period(-2, -1)
            ),
            format!("mine=true&repository=github.com/acme/a&{}", period(-2, -1)),
            format!(
                "mine=true&policy_source={POLICY}&policy_path=.&policy_ref={REF}&{}",
                period(-2, -1)
            ),
            format!(
                "{ACME}&rule_set_source={SETS}&rule_set_path=sets&rule_set_id=s1&{}",
                period(-2, -1)
            ),
            format!(
                "class_source={POLICY}&class_path=.&class_ref={REF}&{}",
                period(-2, -1)
            ),
            format!("class_id=gold&{}", period(-2, -1)),
            format!("{}&{}", class("bad%20id"), period(-2, -1)),
            format!("{}&{}", class(&"x".repeat(129)), period(-2, -1)),
            format!(
                "class_source=no-source&class_path=.&class_ref={REF}&class_id=gold&{}",
                period(-2, -1)
            ),
            format!("{}&class_id=gold&{}", class("gold"), period(-2, -1)),
            format!("property=tier&{}", period(-2, -1)),
            format!("value=gold&{}", period(-2, -1)),
            format!("property=&value=gold&{}", period(-2, -1)),
            format!("property=tier&value={}&{}", "v".repeat(76), period(-2, -1)),
            format!("property=tier&value=a%00b&{}", period(-2, -1)),
            format!("property=tier&value=gold&value=gold&{}", period(-2, -1)),
            format!("{}&all=true&{}", class("gold"), period(-2, -1)),
            format!("property=tier&value=gold&all=true&{}", period(-2, -1)),
            format!(
                "{}&repository=github.com/acme/a&{}",
                class("gold"),
                period(-2, -1)
            ),
            format!(
                "property=tier&value=gold&policy_source={POLICY}&policy_path=.&policy_ref={REF}&{}",
                period(-2, -1)
            ),
            format!(
                "property=tier&value=gold&rule_set_source={SETS}&rule_set_path=sets&rule_set_id=s1&{}",
                period(-2, -1)
            ),
        ] {
            assert_eq!(
                world.status_of(report, &query).await,
                400,
                "{report}?{query}"
            );
        }
    }

    let hidden = format!("repository=github.com/acme/hidden&{}", period(-10, -5));
    let report = world.report("compliance", &hidden).await;
    assert_eq!(report["repositories"], 0);
    assert_eq!(report["owners"], json!([]));
    assert_eq!(series(&report["days"], "outcomes", "failing"), [0; 6]);
    assert_eq!(series(&report["days"], "", "without_history"), [0; 6]);
    let violations = world.report("violations", &hidden).await;
    assert_eq!(
        violations,
        json!({ "repositories": 0, "recorded_since": null, "violations": [] })
    );
}

// @verifies REQ-0130, REQ-0132: failing intervals before the period are left out, those across and inside it and the open one are listed with their bounds, and one that began with the history is marked.
#[tokio::test]
async fn the_violation_report_lists_the_failing_intervals_of_the_period() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({})),
                ("b", &[VIEWER], json!({})),
                ("hidden", &[STRANGER], json!({})),
            ],
        )
        .await;
    world.status("acme/a", "current:PASS", at(-50, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-40, 10)).await;
    world.outcome("acme/a", "s1", "met", at(-30, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-12, 10)).await;
    world.outcome("acme/a", "s1", "met", at(-8, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-7, 10)).await;
    world.outcome("acme/a", "s1", "met", at(-6, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-5, 10)).await;
    world.outcome("acme/b", "s1", "failing", at(-9, 10)).await;
    world
        .interval("acme/b", Some("s2"), "failing", at(-6, 0), true)
        .await;
    world
        .outcome("acme/hidden", "s1", "failing", at(-9, 10))
        .await;

    let report = world
        .report("violations", &format!("{ACME}&{}", period(-10, -5)))
        .await;
    let time = |offset: i64| at(offset, 10).format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    assert_eq!(
        report,
        json!({
            "repositories": 2,
            "recorded_since": day(-50),
            "violations": [
                { "repository": "github.com/acme/a", "set": set("s1"), "start": time(-5),
                  "end": null, "outcome": "failing", "next_outcome": null,
                  "history_start": false },
                { "repository": "github.com/acme/b", "set": set("s2"),
                  "start": at(-6, 0).format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
                  "end": null, "outcome": "failing", "next_outcome": null,
                  "history_start": false },
                { "repository": "github.com/acme/a", "set": set("s1"), "start": time(-7),
                  "end": time(-6), "outcome": "failing", "next_outcome": "met",
                  "history_start": false },
                { "repository": "github.com/acme/b", "set": set("s1"), "start": time(-9),
                  "end": null, "outcome": "failing", "next_outcome": null,
                  "history_start": true },
                { "repository": "github.com/acme/a", "set": set("s1"), "start": time(-12),
                  "end": time(-8), "outcome": "failing", "next_outcome": "met",
                  "history_start": false }
            ]
        })
    );
}

// @verifies REQ-0130, REQ-0132: the violation report states the outcome that followed each interval, and for one repository on request lists the intervals of every outcome but `not_required`, a forecast that has not begun ending nothing.
#[tokio::test]
async fn the_violation_report_states_the_following_outcome_and_lists_every_outcome() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[("a", &[VIEWER], json!({})), ("b", &[VIEWER], json!({}))],
        )
        .await;
    world.status("acme/a", "current:PASS", at(-50, 10)).await;
    world.outcome("acme/a", "s1", "outdated", at(-40, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-30, 10)).await;
    world.outcome("acme/a", "s1", "met", at(-20, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-10, 10)).await;
    world.outcome("acme/a", "s1", "waived", at(-8, 10)).await;
    world.outcome("acme/a", "s1", "failing", at(-6, 10)).await;
    world
        .outcome("acme/a", "s1", "not_required", at(-4, 10))
        .await;
    world
        .interval("acme/a", Some("s1"), "met", at(5, 10), true)
        .await;
    world.outcome("acme/a", "s2", "missing", at(-9, 10)).await;
    world
        .outcome("acme/a", "s2", "no_evidence", at(-3, 10))
        .await;
    world.outcome("acme/b", "s1", "failing", at(-9, 10)).await;
    let time = |offset: i64| at(offset, 10).format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    let query = |extra: &str| format!("repository=github.com/acme/a&{}{extra}", period(-35, 0));

    let failing = world.report("violations", &query("")).await;
    let ends: Vec<(&Value, &Value)> = failing["violations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|entry| (&entry["outcome"], &entry["next_outcome"]))
        .collect();
    assert_eq!(
        ends,
        [
            (&json!("failing"), &json!("not_required")),
            (&json!("failing"), &json!("waived")),
            (&json!("failing"), &json!("met")),
        ]
    );
    assert_eq!(
        failing,
        world
            .report("violations", &query("&outcomes=failing"))
            .await
    );

    let all = world.report("violations", &query("&outcomes=all")).await;
    let listed: Vec<(&Value, &Value, &Value, &Value)> = all["violations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|entry| {
            (
                &entry["set"]["id"],
                &entry["outcome"],
                &entry["start"],
                &entry["end"],
            )
        })
        .collect();
    let (s1, s2) = (json!("s1"), json!("s2"));
    let times: Vec<Value> = [-3, -9, -6, -8, -10, -20, -30, -40]
        .iter()
        .map(|offset| json!(time(*offset)))
        .collect();
    assert_eq!(
        listed,
        [
            (&s2, &json!("no_evidence"), &times[0], &Value::Null),
            (&s1, &json!("failing"), &times[2], &json!(time(-4))),
            (&s1, &json!("waived"), &times[3], &json!(time(-6))),
            (&s2, &json!("missing"), &times[1], &json!(time(-3))),
            (&s1, &json!("failing"), &times[4], &json!(time(-8))),
            (&s1, &json!("met"), &times[5], &json!(time(-10))),
            (&s1, &json!("failing"), &times[6], &json!(time(-20))),
            (&s1, &json!("outdated"), &times[7], &json!(time(-30))),
        ]
    );
    let after: Vec<&Value> = all["violations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|entry| &entry["next_outcome"])
        .collect();
    assert_eq!(after[0], &Value::Null);
    assert_eq!(after[1], &json!("not_required"));
    assert_eq!(
        all["violations"][5]["next_outcome"], "failing",
        "a forecast that has not begun ends nothing: the open met interval is not listed"
    );

    for query in [
        format!("{ACME}&{}&outcomes=all", period(-35, 0)),
        format!(
            "rule_set_source={SETS}&rule_set_path=sets&rule_set_id=s1&{}&outcomes=all",
            period(-35, 0)
        ),
        query("&outcomes=every"),
        query("&outcomes="),
        query("&outcomes=all&outcomes=all"),
    ] {
        assert_eq!(world.status_of("violations", &query).await, 400, "{query}");
    }
    for report in ["compliance", "exemptions", "rule-effectiveness"] {
        assert_eq!(
            world.status_of(report, &query("&outcomes=failing")).await,
            400,
            "{report}"
        );
    }
}

fn policy(base_minimum: &str, waivers: &Value) -> Value {
    json!({
        "classes": {
            "everyone": { "type": "all" },
            "gold": { "type": "attribute", "name": "tier", "values": ["gold"] }
        },
        "assignments": [
            { "rule_set": set("base"), "classes": ["everyone"],
              "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" },
                         { "date": day(-3).to_string(), "minimum_version": base_minimum }] },
            { "rule_set": set("gold"), "classes": ["gold"],
              "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" }] }
        ],
        "waivers": waivers
    })
}

// @verifies REQ-0130, REQ-0133: monitoring intervals with note and actor and waived intervals with the waiver that applied are listed when they intersect the period, also for a policy scope.
#[tokio::test]
async fn the_exemption_report_lists_monitoring_and_waived_intervals() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[("a", &[VIEWER], json!({})), ("b", &[VIEWER], json!({}))],
        )
        .await;
    let waiver = json!([{
        "repository": "github.com/acme/a", "rule_set": set("base"),
        "reason": "Replaced next quarter.", "expires": day(20).to_string()
    }]);
    world.register("1.0", policy("2.0", &waiver)).await;
    world.bind().await;
    world
        .backdate("policy_states", "registered_at", "true", at(-40, 0))
        .await;
    world
        .backdate("policy_binding_events", "occurred_at", "true", at(-35, 0))
        .await;
    world.status("acme/a", "current:PASS", at(-50, 10)).await;
    world.outcome("acme/a", "base", "waived", at(-9, 10)).await;
    world.outcome("acme/a", "base", "met", at(-6, 10)).await;
    world
        .monitoring("acme/a", Some("ignored"), at(-12, 10))
        .await;
    world
        .monitoring("acme/a", Some("lenient"), at(-8, 10))
        .await;
    world.monitoring("acme/a", None, at(-7, 10)).await;
    world
        .monitoring("acme/b", Some("lenient"), at(-2, 10))
        .await;

    let time = |offset: i64| at(offset, 10).format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    let monitoring = |mode: &str, start: i64, end: i64| {
        json!({
            "kind": mode, "repository": "github.com/acme/a", "start": time(start),
            "end": time(end), "note": "Migrating to the new CI.", "actor": "5",
            "actor_name": "Ada"
        })
    };
    let expected = |repositories: i64| {
        json!({
            "repositories": repositories,
            "recorded_since": day(-50),
            "exemptions": [
                monitoring("lenient", -8, -7),
                { "kind": "waived", "repository": "github.com/acme/a", "set": set("base"),
                  "start": time(-9), "end": time(-6), "history_start": false,
                  "waiver": { "reason": "Replaced next quarter.", "expires": day(20).to_string(),
                              "policy": { "source": POLICY, "path": ".", "ref": REF,
                                          "version": "1.0" },
                              "sender": POLICY } },
                monitoring("ignored", -12, -8)
            ]
        })
    };
    assert_eq!(
        world
            .report("exemptions", &format!("{ACME}&{}", period(-10, -5)))
            .await,
        expected(2)
    );
    assert_eq!(
        world
            .report(
                "exemptions",
                &format!(
                    "policy_source={POLICY}&policy_path=.&policy_ref={REF}&{}",
                    period(-10, -5)
                )
            )
            .await,
        expected(2),
        "the owner bound the policy during the period"
    );
    let before_binding = world
        .report(
            "exemptions",
            &format!(
                "policy_source={POLICY}&policy_path=.&policy_ref={REF}&{}",
                period(-60, -50)
            ),
        )
        .await;
    assert_eq!(
        before_binding,
        json!({ "repositories": 0, "recorded_since": null, "exemptions": [] })
    );
}

/// The statement of a report over a period with every repository visible, whose rows the test
/// compares as JSON values.
fn rows_statement(series: &str, report: &str) -> String {
    format!(
        "select coalesce(jsonb_agg(to_jsonb(r)), '[]'::jsonb) from (
             with visible as (select repository_id from repository_inventory), filtered as (
                 select repository_id from visible
                 where coalesce($10::text, $11::text, $12::text, $13::text, $14::text, $15::text) is not null
             ), pushable as (select repository_id from visible where $9::boolean), {}, {series}{report}
         ) as r",
        include_str!("../src/report_scope.sql")
    )
}

async fn report_rows(
    world: &World,
    statement: &str,
    scope: (&str, [Option<&str>; 3]),
    first: NaiveDate,
    last: NaiveDate,
    outcomes: &str,
) -> Vec<String> {
    let rows: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(statement.to_owned()))
        .bind(0_i64)
        .bind(0_i64)
        .bind(scope.0)
        .bind(scope.1[0])
        .bind(scope.1[1])
        .bind(scope.1[2])
        .bind(first)
        .bind(last)
        .bind(false)
        .bind(None::<&str>)
        .bind(None::<&str>)
        .bind(None::<&str>)
        .bind(None::<&str>)
        .bind(None::<&str>)
        .bind(None::<&str>)
        .bind(true)
        .bind(outcomes)
        .fetch_one(&world.pool)
        .await
        .expect("the report statement runs");
    // The states of the repositories derive from the series compared here; their own tests
    // compare them with the kept end-of-day rows. A change of zero counts nothing on either side.
    let mut rows: Vec<String> = rows
        .as_array()
        .expect("rows")
        .iter()
        .filter(|row| row["dimension"] != "state" && row["change"] != 0)
        .map(Value::to_string)
        .collect();
    rows.sort();
    rows
}

// @verifies REQ-0130, REQ-0131, REQ-0132, REQ-0133: the reports over state intervals and monitoring events read only the part of each series that the period needs and return what reading every series whole returns, for every period and scope.
#[tokio::test]
async fn the_interval_reports_read_only_the_series_a_period_needs() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[("a", &[VIEWER], json!({})), ("b", &[VIEWER], json!({}))],
        )
        .await;
    world.sync("other", &[("c", &[VIEWER], json!({}))]).await;
    let waiver = json!([{
        "repository": "github.com/acme/a", "rule_set": set("base"),
        "reason": "Replaced next quarter.", "expires": day(20).to_string()
    }]);
    world.register("1.0", policy("2.0", &waiver)).await;
    world.bind().await;
    world
        .backdate("policy_states", "registered_at", "true", at(-40, 0))
        .await;
    world
        .backdate("policy_binding_events", "occurred_at", "true", at(-35, 0))
        .await;
    world.status("acme/a", "current:PASS", at(-30, 10)).await;
    world.status("acme/a", "pending:FAIL", at(-10, 10)).await;
    world.status("acme/a", "current:PASS", at(-10, 14)).await;
    world.status("acme/a", "overdue:FAIL", at(-4, 9)).await;
    world.outcome("acme/a", "base", "met", at(-30, 10)).await;
    world
        .outcome("acme/a", "base", "failing", at(-12, 10))
        .await;
    world.outcome("acme/a", "base", "waived", at(-9, 8)).await;
    world.outcome("acme/a", "base", "met", at(-9, 9)).await;
    world.outcome("acme/a", "base", "waived", at(-7, 10)).await;
    world
        .interval("acme/a", Some("base"), "outdated", at(-5, 0), true)
        .await;
    world.outcome("acme/a", "base", "failing", at(-3, 10)).await;
    world
        .interval(
            "acme/a",
            Some("base"),
            "outdated",
            Utc::now() + TimeDelta::minutes(30),
            true,
        )
        .await;
    world
        .outcome("acme/a", "gold", "failing", at(-14, 10))
        .await;
    world
        .outcome("acme/a", "gold", "not_required", at(-6, 10))
        .await;
    world
        .status("acme/b", "never_integrated", at(-13, 10))
        .await;
    world
        .outcome("acme/b", "base", "missing", at(-13, 10))
        .await;
    world.outcome("acme/b", "base", "met", at(-2, 10)).await;
    world.status("other/c", "current:PASS", at(-40, 10)).await;
    world
        .outcome("other/c", "base", "failing", at(-40, 10))
        .await;
    world.outcome("other/c", "base", "met", at(-1, 10)).await;
    world
        .monitoring("acme/a", Some("lenient"), at(-20, 10))
        .await;
    world.monitoring("acme/a", None, at(-11, 9)).await;
    world
        .monitoring("acme/a", Some("ignored"), at(-11, 10))
        .await;
    world.monitoring("acme/a", None, at(-2, 10)).await;
    world
        .monitoring("acme/b", Some("lenient"), at(-5, 10))
        .await;

    let series = include_str!("../src/report_series.sql").to_owned() + ", ";
    let with_codes = series.clone() + include_str!("../src/repository_day_codes.sql") + ", ";
    let reports = [
        (
            rows_statement(
                &with_codes,
                &(include_str!("../src/report_compliance.sql").to_owned()
                    + ", "
                    + include_str!("../src/report_compliance_select.sql")),
            ),
            rows_statement("", include_str!("support/unbounded_report_compliance.sql")),
            "",
        ),
        (
            rows_statement(&series, include_str!("../src/report_violations.sql")),
            rows_statement("", include_str!("support/unbounded_report_violations.sql")),
            "failing",
        ),
        (
            rows_statement(&series, include_str!("../src/report_violations.sql")),
            rows_statement("", include_str!("support/unbounded_report_violations.sql")),
            "all",
        ),
        (
            rows_statement(&series, include_str!("../src/report_exemptions.sql")),
            rows_statement("", include_str!("support/unbounded_report_exemptions.sql")),
            "",
        ),
    ];
    let scopes = [
        (
            "selection",
            [Some("github"), Some("github.com"), Some("acme")],
        ),
        ("selection", [None; 3]),
        (
            "repository",
            [Some("github.com/acme/a"), Some(""), Some("")],
        ),
        ("policy", [Some(POLICY), Some("."), Some(REF)]),
        ("rule_set", [Some(SETS), Some("sets"), Some("base")]),
    ];
    for first in -16..=1 {
        for last in first..=1 {
            for scope in scopes {
                for (bounded, unbounded, outcomes) in &reports {
                    let (first, last) = (day(first), day(last));
                    assert_eq!(
                        report_rows(&world, bounded, scope, first, last, outcomes).await,
                        report_rows(&world, unbounded, scope, first, last, outcomes).await,
                        "{} {first} to {last}, {outcomes}",
                        scope.0
                    );
                }
            }
        }
    }
}

// @verifies REQ-0134: the policies, versions, classes, required Rule Sets and recorded state of a repository are those at the end of the day, and an invisible repository has none.
#[tokio::test]
async fn the_point_in_time_report_states_what_applied_then() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({ "tier": "gold" })),
                ("hidden", &[STRANGER], json!({})),
            ],
        )
        .await;
    world.register("1.0", policy("2.0", &json!([]))).await;
    world.bind().await;
    world
        .backdate("policy_states", "registered_at", "true", at(-40, 0))
        .await;
    world
        .backdate("policy_binding_events", "occurred_at", "true", at(-35, 0))
        .await;
    world
        .backdate(
            "repository_property_history",
            "observed_at",
            "true",
            at(-20, 0),
        )
        .await;
    world.register("1.1", policy("2.5", &json!([]))).await;
    world
        .backdate(
            "policy_states",
            "registered_at",
            "version = '1.1'",
            at(-4, 0),
        )
        .await;
    world.status("acme/a", "overdue:FAIL", at(-21, 10)).await;
    sqlx::query("update repository_state_intervals set step = 2 where valid_from = $1")
        .bind(at(-21, 10))
        .execute(&world.pool)
        .await
        .expect("record the overdue step");
    world.outcome("acme/a", "base", "met", at(-21, 10)).await;
    world
        .monitoring("acme/a", Some("lenient"), at(-12, 10))
        .await;
    world
        .interval(
            "acme/a",
            Some("base"),
            "outdated",
            Utc::now() + TimeDelta::hours(1),
            true,
        )
        .await;

    let point = |date: NaiveDate| format!("repository=github.com/acme/a&date={date}");
    let requirement =
        |id: &str, minimum: &str, stage: i64, version: &str, assignment: i64, outcome: Value| {
            json!({
                "set": set(id), "minimum_version": minimum, "stage_date": day(stage).to_string(),
                "policy": { "source": POLICY, "path": ".", "ref": REF, "version": version },
                "assignment": assignment, "waiver": null, "outcome": outcome
            })
        };

    let before = world.report("point-in-time", &point(day(-38))).await;
    assert_eq!(
        before,
        json!({ "repositories": 1, "history": false, "status": null, "check": null, "monitoring": null,
                "policies": [], "sets": [] }),
        "the binding was not yet in force"
    );

    let unclassified = world.report("point-in-time", &point(day(-25))).await;
    assert_eq!(
        unclassified["policies"],
        json!([{ "source": POLICY, "path": ".", "ref": REF, "version": "1.0",
                 "classes": ["everyone"] }]),
        "the property was not yet observed"
    );
    assert_eq!(unclassified["history"], false);
    assert_eq!(
        unclassified["sets"],
        json!([requirement("base", "1.0", -30, "1.0", 0, Value::Null)])
    );

    let then = world.report("point-in-time", &point(day(-10))).await;
    assert_eq!(
        then,
        json!({
            "repositories": 1, "history": true,
            "status": { "state": "overdue", "verdict": "FAIL", "step": 2 },
            "check": null,
            "monitoring": { "mode": "lenient", "note": "Migrating to the new CI." },
            "policies": [{ "source": POLICY, "path": ".", "ref": REF, "version": "1.0",
                           "classes": ["everyone", "gold"] }],
            "sets": [
                requirement("base", "1.0", -30, "1.0", 0, json!("met")),
                requirement("gold", "1.0", -30, "1.0", 1, Value::Null)
            ]
        })
    );

    let now = world.report("point-in-time", &point(today())).await;
    assert_eq!(now["policies"][0]["version"], "1.1");
    assert_eq!(
        now["sets"][0],
        requirement(
            "base",
            "2.5",
            -3,
            "1.1",
            0,
            now["sets"][0]["outcome"].clone()
        ),
        "a newer version and a stage in force since then apply"
    );
    assert_ne!(
        now["sets"][0]["outcome"], "outdated",
        "a forecast that has not begun does not count"
    );

    let hidden = world
        .report(
            "point-in-time",
            &format!("repository=github.com/acme/hidden&date={}", day(-10)),
        )
        .await;
    assert_eq!(
        hidden,
        json!({ "repositories": 0, "history": false, "status": null, "check": null, "monitoring": null,
                "policies": [], "sets": [] })
    );
    for query in [
        point(day(1)),
        "repository=github.com/acme/a".to_owned(),
        format!("date={}", day(-1)),
        format!("{}&date={}", point(day(-2)), day(-1)),
        format!("{}&from={}", point(day(-2)), day(-1)),
    ] {
        assert_eq!(
            world.status_of("point-in-time", &query).await,
            400,
            "{query}"
        );
    }
}

const RULES: &str = "github.com/team/rules";
const DEVELOPER: &str = "developer";

fn sha(digit: char) -> String {
    std::iter::repeat_n(digit, 40).collect()
}

fn rule(id: &str) -> Value {
    json!({ "source": RULES, "path": "checks", "id": id, "version": "1.0" })
}

impl World {
    /// A local run of the developer's agent with a result of `lint` and `test` each.
    async fn run(&self, repository: &str, run_id: &str, point: &str, lint: &str, test: &str) {
        let results: Vec<Value> = [("lint", lint), ("test", test)]
            .into_iter()
            .map(|(id, status)| {
                let mut metadata = rule(id);
                metadata["digest"] = json!("sha256:rule");
                json!({ "id": id, "kind": "check", "status": status, "rule": metadata })
            })
            .collect();
        let overall = if lint == "PASS" && test == "PASS" {
            "PASS"
        } else {
            "FAIL"
        };
        self.submit(
            "/v1/attestations",
            json!({
                "sender": DEVELOPER,
                "attestation": {
                    "schema_version": 1, "repository": format!("github.com/acme/{repository}"),
                    "run_id": run_id, "agent": "claude", "execution_points": [point],
                    "overall": overall, "results": results
                }
            }),
        )
        .await;
    }

    async fn push(&self, repository: &str, commit: &str, run_ids: &[&str]) {
        self.submit(
            "/v1/pushes",
            json!({
                "repository": format!("github.com/acme/{repository}"), "sender": DEVELOPER,
                "truncated": false,
                "commits": [{ "commit": commit, "run_ids": run_ids }],
                "ref_updates": [{ "ref": "refs/heads/main", "old": null, "new": commit }]
            }),
        )
        .await;
    }

    async fn check(&self, repository: &str, commit: &str, agent: Option<&str>) {
        let mut attestation = json!({
            "schema_version": 1, "repository": format!("github.com/acme/{repository}"),
            "commit": commit, "execution_points": ["check"], "overall": "PASS", "results": []
        });
        if let Some(agent) = agent {
            attestation["agent"] = json!(agent);
        }
        self.submit(
            "/v1/attestations",
            json!({ "sender": "ci", "attestation": attestation }),
        )
        .await;
    }
}

fn run_id(number: u32) -> String {
    format!("0190a000-0000-7000-8000-{number:012}")
}

/// Repositories `a` and `b` that the viewer sees and `c` that only a stranger sees. In `a`, a
/// commit pushed and checked 40 days ago after a failing run, and today a commit with a failing
/// and a passing pre-commit run and a pre-push run, a commit with one pre-commit run, a commit
/// pushed without runs and a commit checked by an agent without being pushed. In `b`, a checked
/// commit without runs, and in `c` a failing pushed run.
async fn hook_world() -> World {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({})),
                ("b", &[VIEWER], json!({})),
                ("c", &[STRANGER], json!({})),
            ],
        )
        .await;
    let old = sha('7');
    world
        .run("a", &run_id(7), "pre-commit", "FAIL", "PASS")
        .await;
    world.push("a", &old, &[&run_id(7)]).await;
    world.check("a", &old, None).await;
    world
        .backdate("rule_result_days", "day", "true", at(-40, 9))
        .await;
    world
        .backdate("commit_summaries", "first_push_at", "true", at(-40, 9))
        .await;
    world
        .backdate("commit_summaries", "first_check_at", "true", at(-40, 10))
        .await;

    let (first, second, third, unpushed) = (sha('1'), sha('2'), sha('3'), sha('4'));
    world
        .run("a", &run_id(1), "pre-commit", "FAIL", "PASS")
        .await;
    world
        .run("a", &run_id(2), "pre-commit", "PASS", "PASS")
        .await;
    world.run("a", &run_id(3), "pre-push", "PASS", "PASS").await;
    world
        .push("a", &first, &[&run_id(1), &run_id(2), &run_id(3)])
        .await;
    world
        .run("a", &run_id(4), "pre-commit", "PASS", "PASS")
        .await;
    world.push("a", &second, &[&run_id(4)]).await;
    world.push("a", &third, &[]).await;
    for commit in [&first, &second, &third] {
        world.check("a", commit, None).await;
    }
    world.check("a", &unpushed, Some("claude")).await;
    world.check("b", &sha('5'), Some("bot")).await;
    world
        .run("c", &run_id(6), "pre-commit", "FAIL", "FAIL")
        .await;
    world.push("c", &sha('6'), &[&run_id(6)]).await;
    world.check("c", &sha('6'), None).await;
    world
}

// @verifies REQ-0130, REQ-0135: rule versions that failed in the period are ranked with runs, failure rate and last failure, those that never failed are listed apart, results outside the period or of an invisible repository do not count, and a selected rule has its runs and failures per day.
#[tokio::test]
async fn the_rule_effectiveness_report_ranks_failing_rules() {
    let world = hook_world().await;
    let report = world
        .report("rule-effectiveness", &format!("{ACME}&{}", period(-7, 0)))
        .await;
    assert_eq!(report["repositories"], 2);
    assert_eq!(
        report["failed"],
        json!({ "total": 1, "entries": [{
            "rule": rule("lint"), "execution_point": "pre-commit", "runs": 3, "not_run": 0, "failures": 1, "errors": 0,
            "failure_rate": 1.0 / 3.0, "last_failure": day(0)
        }] })
    );
    assert_eq!(
        report["never_failed"],
        json!({ "total": 3, "entries": [
            { "rule": rule("test"), "execution_point": "pre-commit", "runs": 3, "not_run": 0 },
            { "rule": rule("lint"), "execution_point": "pre-push", "runs": 1, "not_run": 0 },
            { "rule": rule("test"), "execution_point": "pre-push", "runs": 1, "not_run": 0 }
        ] })
    );
    assert_eq!(report["series"], Value::Null);

    let selected = format!(
        "{ACME}&{}&rule_source={RULES}&rule_path=checks&rule_id=lint&rule_version=1.0\
         &execution_point=pre-commit",
        period(-40, 0)
    );
    let series = world.report("rule-effectiveness", &selected).await;
    let days = series["series"]["days"].as_array().expect("days");
    assert_eq!(days.len(), 41);
    assert_eq!(
        (days[0].clone(), days[40].clone()),
        (
            json!({ "date": day(-40), "runs": 1, "not_run": 0, "failures": 1, "errors": 0 }),
            json!({ "date": day(0), "runs": 3, "not_run": 0, "failures": 1, "errors": 0 })
        )
    );
    assert_eq!(
        days[1],
        json!({ "date": day(-39), "runs": 0, "not_run": 0, "failures": 0, "errors": 0 })
    );
    assert_eq!(series["failed"]["entries"][0]["runs"], 4);

    let without_metadata = format!(
        "{ACME}&{}&rule_source=&rule_path=&rule_id=lint&rule_version=&execution_point=pre-commit",
        period(-1, 0)
    );
    let unknown = world.report("rule-effectiveness", &without_metadata).await;
    assert_eq!(
        series_of(&unknown["series"]["days"], "runs"),
        [0, 0],
        "a rule with metadata is not counted under its result ID"
    );

    let hidden = world
        .report(
            "rule-effectiveness",
            &format!("repository=github.com/acme/c&{}", period(-7, 0)),
        )
        .await;
    assert_eq!(
        (&hidden["repositories"], &hidden["failed"]["total"]),
        (&json!(0), &json!(0))
    );

    for query in [
        format!("{ACME}&{}&rule_id=lint", period(-7, 0)),
        format!(
            "{ACME}&{}&rule_source={RULES}&rule_path=checks&rule_id=lint&rule_version=1\
             &execution_point=pre-commit",
            period(-7, 0)
        ),
        format!(
            "{ACME}&{}&rule_source={RULES}&rule_path=&rule_id=lint&rule_version=\
             &execution_point=pre-commit",
            period(-7, 0)
        ),
        format!(
            "{ACME}&{}&rule_source=&rule_path=&rule_id=lint&rule_version=&execution_point=",
            period(-7, 0)
        ),
    ] {
        assert_eq!(
            world.status_of("rule-effectiveness", &query).await,
            400,
            "{query}"
        );
    }
    let compliance_with_rule = format!(
        "{ACME}&{}&rule_source=&rule_path=&rule_id=lint&rule_version=&execution_point=pre-commit",
        period(-7, 0)
    );
    for report in ["compliance", "hook-friction", "hook-coverage"] {
        assert_eq!(
            world.status_of(report, &compliance_with_rule).await,
            400,
            "{report}"
        );
    }
}

fn series_of(days: &Value, count: &str) -> Vec<i64> {
    series(days, "", count)
}

// @verifies REQ-0135: the errors among the failures and the not run results among the runs are counted in the lists and the series, and `rank=errors` lists only the rules with an error, ranked by errors.
#[tokio::test]
async fn the_rule_effectiveness_report_counts_errors_and_ranks_by_them() {
    let world = hook_world().await;
    sqlx::query(
        "insert into rule_result_days
             (repository_id, day, rule_source, rule_path, rule_local_id, rule_version,
              execution_point, runs, pass_count, fail_count, error_count, not_run_count)
         values (identify_repository('github.com/acme/b'), $1, $2, 'checks', 'erroring', '1.0', 'pre-commit', 6, 0, 1, 3, 2),
                (identify_repository('github.com/acme/b'), $1, $2, 'checks', 'failing', '1.0', 'pre-commit', 9, 0, 9, 0, 0),
                (identify_repository('github.com/acme/b'), $1, $2, 'checks', 'broken', '1.0', 'pre-commit', 2, 0, 0, 2, 0),
                (identify_repository('github.com/acme/b'), $1, $2, 'checks', 'idle', '1.0', 'pre-commit', 5, 1, 0, 0, 4)",
    )
    .bind(day(-1))
    .bind(RULES)
    .execute(&world.pool)
    .await
    .expect("insert the aggregates");
    let query = format!("{ACME}&{}", period(-7, 0));

    let by_failures = world.report("rule-effectiveness", &query).await;
    let entries = by_failures["failed"]["entries"]
        .as_array()
        .expect("entries");
    let failures: Vec<(&Value, &Value, &Value)> = entries
        .iter()
        .map(|entry| (&entry["rule"]["id"], &entry["failures"], &entry["errors"]))
        .collect();
    assert_eq!(
        failures,
        [
            (&json!("failing"), &json!(9), &json!(0)),
            (&json!("erroring"), &json!(4), &json!(3)),
            (&json!("broken"), &json!(2), &json!(2)),
            (&json!("lint"), &json!(1), &json!(0)),
        ]
    );
    assert_eq!(entries[1]["not_run"], 2);
    let idle = by_failures["never_failed"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["rule"]["id"] == "idle")
        .expect("the rule that never failed");
    assert_eq!((&idle["runs"], &idle["not_run"]), (&json!(5), &json!(4)));
    assert_eq!(
        by_failures,
        world
            .report("rule-effectiveness", &format!("{query}&rank=failures"))
            .await
    );

    let by_errors = world
        .report("rule-effectiveness", &format!("{query}&rank=errors"))
        .await;
    let ranked: Vec<(&Value, &Value, &Value)> = by_errors["failed"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| (&entry["rule"]["id"], &entry["failures"], &entry["errors"]))
        .collect();
    assert_eq!(
        ranked,
        [
            (&json!("erroring"), &json!(4), &json!(3)),
            (&json!("broken"), &json!(2), &json!(2)),
        ]
    );
    assert_eq!(by_errors["failed"]["total"], 2);
    assert_eq!(by_errors["never_failed"], by_failures["never_failed"]);

    let selected = format!(
        "{query}&rule_source={RULES}&rule_path=checks&rule_id=erroring&rule_version=1.0\
         &execution_point=pre-commit"
    );
    let series = world.report("rule-effectiveness", &selected).await;
    let days = series["series"]["days"].as_array().expect("days");
    assert_eq!(
        days[6],
        json!({ "date": day(-1), "runs": 6, "not_run": 2, "failures": 4, "errors": 3 })
    );
    assert_eq!(days[0]["errors"], 0);

    for rank in [
        "rank=speed",
        "rank=",
        "rank=errors&rank=errors",
        "rank=Errors",
    ] {
        assert_eq!(
            world
                .status_of("rule-effectiveness", &format!("{query}&{rank}"))
                .await,
            400,
            "{rank}"
        );
    }
    assert_eq!(
        world
            .status_of("compliance", &format!("{query}&rank=errors"))
            .await,
        400
    );
}

// @verifies REQ-0135: the ranked lists hold at most 100 entries and state how many there are.
#[tokio::test]
async fn the_rule_effectiveness_report_bounds_its_lists() {
    let world = hook_world().await;
    sqlx::query(
        "insert into rule_result_days
             (repository_id, day, rule_source, rule_path, rule_local_id, rule_version,
              execution_point, runs, pass_count)
         select identify_repository('github.com/acme/b'), $1, '', '', 'generated-' || n, '', 'pre-commit', 1, 1
         from generate_series(1, 120) as n",
    )
    .bind(day(-1))
    .execute(&world.pool)
    .await
    .expect("insert the aggregates");
    let report = world
        .report("rule-effectiveness", &format!("{ACME}&{}", period(-7, 0)))
        .await;
    assert_eq!(report["never_failed"]["total"], 123);
    assert_eq!(
        report["never_failed"]["entries"]
            .as_array()
            .expect("entries")
            .len(),
        100
    );
    assert_eq!(
        report["never_failed"]["entries"][1]["rule"],
        json!({ "source": "", "path": "", "id": "generated-1", "version": "" }),
        "equal runs rank by rule in code point order, an empty source first"
    );
}

// @verifies REQ-0130, REQ-0136: commits first pushed in the period count per day and execution point with their runs, repeated runs and runs not passed, the rules that failed in their runs not passed are ranked, and commits pushed before the period or in an invisible repository do not count.
#[tokio::test]
async fn the_hook_friction_report_counts_runs_per_pushed_commit() {
    let world = hook_world().await;
    let report = world
        .report("hook-friction", &format!("{ACME}&{}", period(-7, 0)))
        .await;
    let points = json!([
        {
            "execution_point": "pre-commit", "commits_with_runs": 2, "commits_with_repeats": 1,
            "runs": 3, "runs_not_passed": 1, "mean_runs": 1.5, "repeat_share": 0.5
        },
        {
            "execution_point": "pre-push", "commits_with_runs": 1, "commits_with_repeats": 0,
            "runs": 1, "runs_not_passed": 0, "mean_runs": 1.0, "repeat_share": 0.0
        }
    ]);
    assert_eq!(
        (
            &report["repositories"],
            &report["commits"],
            &report["points"]
        ),
        (&json!(2), &json!(3), &points)
    );
    let days = report["days"].as_array().expect("days");
    assert_eq!(days.len(), 8);
    assert_eq!(
        days[7],
        json!({ "date": day(0), "commits": 3, "points": points })
    );
    assert_eq!(
        days[0],
        json!({ "date": day(-7), "commits": 0, "points": [] })
    );
    assert_eq!(
        report["rules"],
        json!({ "total": 1, "entries": [{
            "rule": rule("lint"), "execution_point": "pre-commit", "runs_not_passed": 1,
            "commits": 1
        }] })
    );

    let earlier = world
        .report("hook-friction", &format!("{ACME}&{}", period(-40, -1)))
        .await;
    assert_eq!(earlier["commits"], 1);
    assert_eq!(earlier["rules"]["entries"][0]["commits"], 1);

    let hidden = world
        .report(
            "hook-friction",
            &format!("repository=github.com/acme/c&{}", period(-7, 0)),
        )
        .await;
    assert_eq!(
        (
            &hidden["repositories"],
            &hidden["commits"],
            &hidden["rules"]
        ),
        (&json!(0), &json!(0), &json!({ "total": 0, "entries": [] }))
    );
}

// @verifies REQ-0130, REQ-0137: commits first checked in the period count as covered when local runs resolve to them, per day, per repository and per repository, sender and agent ranked from the lowest share, and commits checked before the period or in an invisible repository do not count.
#[tokio::test]
async fn the_hook_coverage_report_shares_checked_commits_with_local_runs() {
    let world = hook_world().await;
    let report = world
        .report("hook-coverage", &format!("{ACME}&{}", period(-7, 0)))
        .await;
    assert_eq!(
        (
            &report["repositories"],
            &report["commits"],
            &report["covered"],
            &report["share"]
        ),
        (&json!(2), &json!(5), &json!(2), &json!(0.4))
    );
    let days = report["days"].as_array().expect("days");
    assert_eq!(
        (days[0].clone(), days[7].clone()),
        (
            json!({ "date": day(-7), "commits": 0, "covered": 0, "share": null }),
            json!({ "date": day(0), "commits": 5, "covered": 2, "share": 0.4 })
        )
    );
    assert_eq!(
        report["by_repository"],
        json!({ "total": 2, "entries": [
            { "repository": "github.com/acme/b", "commits": 1, "covered": 0, "share": 0.0 },
            { "repository": "github.com/acme/a", "commits": 4, "covered": 2, "share": 0.5 }
        ] })
    );
    assert_eq!(
        report["by_sender"],
        json!({ "total": 3, "entries": [
            {
                "repository": "github.com/acme/a", "sender": "ci", "agent": "claude",
                "commits": 1, "covered": 0, "share": 0.0
            },
            {
                "repository": "github.com/acme/b", "sender": "ci", "agent": "bot",
                "commits": 1, "covered": 0, "share": 0.0
            },
            {
                "repository": "github.com/acme/a", "sender": "ci", "agent": null,
                "commits": 3, "covered": 2, "share": 2.0 / 3.0
            }
        ] })
    );

    let earlier = world
        .report(
            "hook-coverage",
            &format!("repository=github.com/acme/a&{}", period(-40, -1)),
        )
        .await;
    assert_eq!(
        (&earlier["commits"], &earlier["covered"]),
        (&json!(1), &json!(1))
    );

    let hidden = world
        .report(
            "hook-coverage",
            &format!("repository=github.com/acme/c&{}", period(-7, 0)),
        )
        .await;
    assert_eq!(
        (
            &hidden["repositories"],
            &hidden["commits"],
            &hidden["share"]
        ),
        (&json!(0), &json!(0), &Value::Null)
    );
}

impl World {
    /// An agent run at `point` in `repository` of the owner acme with one result per rule ID,
    /// version and status, and the identifier of its attestation.
    async fn attest(
        &self,
        repository: &str,
        point: &str,
        results: &[(&str, &str, &str)],
    ) -> String {
        let results: Vec<Value> = results
            .iter()
            .map(|(id, version, status)| {
                let mut metadata = rule(id);
                metadata["version"] = json!(version);
                metadata["digest"] = json!("sha256:rule");
                json!({ "id": id, "kind": "check", "status": status, "rule": metadata })
            })
            .collect();
        self.submit(
            "/v1/attestations",
            json!({
                "sender": DEVELOPER,
                "attestation": {
                    "schema_version": 1, "repository": format!("github.com/acme/{repository}"),
                    "commit": sha('9'), "agent": "claude", "execution_points": [point],
                    "overall": "FAIL", "results": results
                }
            }),
        )
        .await;
        sqlx::query_scalar(
            "select id::text from attestations order by received_at desc, id desc limit 1",
        )
        .fetch_one(&self.pool)
        .await
        .expect("the newest attestation")
    }

    async fn rule_failures_as(&self, viewer: i64, query: &str) -> (u16, Value) {
        let (status, body) = self
            .read_as(viewer, format!("/v1/rules/failures?{query}"))
            .await;
        if status == 200 {
            let errors: Vec<String> = validator("rule-failures")
                .iter_errors(&body)
                .map(|error| error.to_string())
                .collect();
            assert!(errors.is_empty(), "{errors:?}: {body}");
        }
        (status, body)
    }

    async fn rule_failures(&self, query: &str) -> Value {
        let (status, body) = self.rule_failures_as(VIEWER, query).await;
        assert_eq!(status, 200, "{query}: {body}");
        body
    }
}

fn lint(rest: &str) -> String {
    format!("rule_source={RULES}&rule_path=checks&rule_id=lint&{rest}")
}

/// The failures of the entries of a read of where a rule failed, by repository.
fn failures_by_repository(read: &Value) -> Vec<(String, i64)> {
    read["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["repository"]
                    .as_str()
                    .expect("a repository")
                    .to_owned(),
                entry["failures"].as_i64().expect("failures"),
            )
        })
        .collect()
}

// @verifies REQ-0145: the visible repositories in which a rule failed are ranked by failures with runs, errors apart, the newest failure and the newest attestation with FAIL, or with ERROR when there is no FAIL; a repository the viewer cannot see counts nowhere, and the failures sum to those of the rule effectiveness report.
#[tokio::test]
async fn the_rule_failures_read_lists_where_a_rule_failed() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({})),
                ("b", &[VIEWER], json!({})),
                ("c", &[STRANGER], json!({})),
                ("d", &[VIEWER], json!({})),
            ],
        )
        .await;
    world
        .attest(
            "a",
            "pre-commit",
            &[("lint", "1.0", "FAIL"), ("test", "1.0", "PASS")],
        )
        .await;
    let errored_before = world
        .attest("a", "pre-commit", &[("lint", "1.0", "ERROR")])
        .await;
    let newest_fail = world
        .attest("a", "pre-commit", &[("lint", "1.0", "FAIL")])
        .await;
    world
        .attest("a", "pre-commit", &[("lint", "1.0", "PASS")])
        .await;
    let only_error = world
        .attest("b", "pre-commit", &[("lint", "1.0", "ERROR")])
        .await;
    world
        .attest("c", "pre-commit", &[("lint", "1.0", "FAIL")])
        .await;
    world
        .attest("d", "pre-commit", &[("lint", "1.0", "PASS")])
        .await;
    let times: Vec<(String, String)> = sqlx::query_as(
        "select id::text, to_char(received_at at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         from attestations",
    )
    .fetch_all(&world.pool)
    .await
    .expect("receipt times");
    let time = |id: &str| {
        times
            .iter()
            .find(|(attestation, _)| attestation == id)
            .map(|(_, at)| at.clone())
            .expect("a stored attestation")
    };

    let read = world.rule_failures(&lint(&period(-7, 0))).await;
    assert_eq!(
        read,
        json!({
            "repositories": 3, "total": 2,
            "entries": [
                {
                    "repository": "github.com/acme/a", "runs": 4, "failures": 3, "errors": 1,
                    "last_failure_at": time(&newest_fail), "failed_attestation": newest_fail,
                    "errored_attestation": null
                },
                {
                    "repository": "github.com/acme/b", "runs": 1, "failures": 1, "errors": 1,
                    "last_failure_at": time(&only_error), "failed_attestation": null,
                    "errored_attestation": only_error
                }
            ]
        })
    );
    assert_ne!(errored_before, newest_fail);

    let effectiveness = world
        .report("rule-effectiveness", &format!("all=true&{}", period(-7, 0)))
        .await;
    let reported: i64 = effectiveness["failed"]["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .filter(|entry| entry["rule"]["id"] == "lint")
        .map(|entry| entry["failures"].as_i64().expect("failures"))
        .sum();
    let listed: i64 = failures_by_repository(&read)
        .iter()
        .map(|(_, failures)| failures)
        .sum();
    assert_eq!(listed, reported);

    let (status, hidden) = world
        .rule_failures_as(STRANGER, &lint(&period(-7, 0)))
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        failures_by_repository(&hidden),
        [("github.com/acme/c".to_owned(), 1)]
    );
    assert_eq!(hidden["repositories"], 1);

    let earlier = world.rule_failures(&lint(&period(-7, -1))).await;
    assert_eq!(
        earlier,
        json!({ "repositories": 0, "total": 0, "entries": [] })
    );
}

// @verifies REQ-0145: a version and an execution point select only the results of that version and of attestations at that point, an unknown rule or one that never failed returns an empty list, and malformed rule or period parameters return 400.
#[tokio::test]
async fn the_rule_failures_read_selects_a_version_and_an_execution_point() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[("a", &[VIEWER], json!({})), ("b", &[VIEWER], json!({}))],
        )
        .await;
    let old = world
        .attest("a", "pre-commit", &[("lint", "1.0", "FAIL")])
        .await;
    let new = world
        .attest("a", "pre-push", &[("lint", "2.0", "FAIL")])
        .await;
    world
        .attest("b", "pre-push", &[("lint", "2.0", "PASS")])
        .await;
    let attestations = |read: &Value| -> Vec<Value> {
        read["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["failed_attestation"].clone())
            .collect()
    };

    let every = world.rule_failures(&lint(&period(-1, 0))).await;
    assert_eq!(every["entries"][0]["failures"], 2);
    assert_eq!(attestations(&every), [json!(new)]);
    let version = world
        .rule_failures(&lint(&format!("rule_version=1.0&{}", period(-1, 0))))
        .await;
    assert_eq!(
        (attestations(&version), &version["repositories"]),
        (vec![json!(old)], &json!(1))
    );
    let point = world
        .rule_failures(&lint(&format!(
            "execution_point=pre-push&{}",
            period(-1, 0)
        )))
        .await;
    assert_eq!(
        (attestations(&point), &point["repositories"]),
        (vec![json!(new)], &json!(2))
    );
    let both = world
        .rule_failures(&lint(&format!(
            "rule_version=1.0&execution_point=pre-push&{}",
            period(-1, 0)
        )))
        .await;
    assert_eq!(
        both,
        json!({ "repositories": 0, "total": 0, "entries": [] })
    );

    let empty = json!({ "repositories": 0, "total": 0, "entries": [] });
    let unknown = format!(
        "rule_source={RULES}&rule_path=checks&rule_id=unknown&{}",
        period(-1, 0)
    );
    assert_eq!(world.rule_failures(&unknown).await, empty);
    let passing = format!(
        "rule_source={RULES}&rule_path=checks&rule_id=test&{}",
        period(-1, 0)
    );
    assert_eq!(world.rule_failures(&passing).await, empty);

    for query in [
        period(-1, 0),
        lint("from=2020-01-01"),
        format!("rule_source={RULES}&rule_path=checks&{}", period(-1, 0)),
        format!(
            "rule_source=&rule_path=&rule_id=lint&rule_version=1.0&{}",
            period(-1, 0)
        ),
        lint(&format!("rule_version=1&{}", period(-1, 0))),
        lint(&format!("execution_point=&{}", period(-1, 0))),
        lint(&format!("rule_id=test&{}", period(-1, 0))),
        lint(&format!("from={}&to={}", day(-400), day(0))),
        lint(&format!("from={}&to={}", day(0), day(1))),
        lint(&format!("outcome=FAIL&{}", period(-1, 0))),
        lint(&format!("all=true&{}", period(-1, 0))),
    ] {
        assert_eq!(
            world.rule_failures_as(VIEWER, &query).await.0,
            400,
            "{query}"
        );
    }
    let without_metadata = format!("rule_source=&rule_path=&rule_id=lint&{}", period(-1, 0));
    assert_eq!(world.rule_failures(&without_metadata).await, empty);
}

// @verifies REQ-0145: at most 100 repositories are listed, ranked by failures and then the newest failure, with the total of all in which the rule failed.
#[tokio::test]
async fn the_rule_failures_read_lists_at_most_one_hundred_with_the_total() {
    let mut world = World::start().await;
    let names: Vec<String> = (0..102).map(|number| format!("r{number:03}")).collect();
    let repositories: Vec<(&str, &[i64], Value)> = names
        .iter()
        .map(|name| (name.as_str(), &[VIEWER][..], json!({})))
        .collect();
    world.sync("acme", &repositories).await;
    for name in &names {
        world
            .attest(name, "pre-commit", &[("lint", "1.0", "FAIL")])
            .await;
    }
    world
        .attest("r000", "pre-commit", &[("lint", "1.0", "FAIL")])
        .await;

    let read = world.rule_failures(&lint(&period(-1, 0))).await;
    assert_eq!(
        (&read["total"], &read["repositories"]),
        (&json!(102), &json!(102))
    );
    let listed = failures_by_repository(&read);
    assert_eq!(listed.len(), 100);
    assert_eq!(listed[0], ("github.com/acme/r000".to_owned(), 2));
    assert_eq!(
        (listed[1].0.as_str(), listed[99].0.as_str()),
        ("github.com/acme/r101", "github.com/acme/r003"),
        "ties are ranked by the newest failure"
    );
}

impl World {
    /// The identifiers of a page of the attestation list as `viewer` reads it.
    async fn listed_as(&self, viewer: i64, query: &str) -> Vec<String> {
        let (status, body) = self
            .read_as(viewer, format!("/v1/attestations?{query}"))
            .await;
        assert_eq!(status, 200, "{query}: {body}");
        body.as_array()
            .expect("a page")
            .iter()
            .map(|summary| summary["id"].as_str().expect("an id").to_owned())
            .collect()
    }
}

// @verifies REQ-0068: a rule alone, with a version and with the status of its result filters the attestation list to the attestations with such a result, combined with the repository and execution point filters, before each page and only over the visible repositories; the newest failing attestation that the read of where a rule failed names is in the list filtered by the rule and FAIL.
#[tokio::test]
async fn the_attestation_list_filters_by_a_rule_and_its_result() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({})),
                ("b", &[VIEWER], json!({})),
                ("c", &[STRANGER], json!({})),
            ],
        )
        .await;
    let first = world
        .attest("a", "pre-commit", &[("lint", "1.0", "FAIL")])
        .await;
    let pushed = world
        .attest("a", "pre-push", &[("lint", "2.0", "PASS")])
        .await;
    let other_rule = world
        .attest("a", "pre-commit", &[("test", "1.0", "FAIL")])
        .await;
    let errored = world
        .attest("b", "pre-commit", &[("lint", "1.0", "ERROR")])
        .await;
    let hidden = world
        .attest("c", "pre-commit", &[("lint", "1.0", "FAIL")])
        .await;
    let newest = world
        .attest(
            "a",
            "pre-commit",
            &[("test", "1.0", "PASS"), ("lint", "1.0", "FAIL")],
        )
        .await;

    assert_eq!(
        world.listed_as(VIEWER, "").await,
        [
            newest.as_str(),
            errored.as_str(),
            other_rule.as_str(),
            pushed.as_str(),
            first.as_str()
        ]
    );
    assert_eq!(
        world.listed_as(VIEWER, &lint("")).await,
        [
            newest.as_str(),
            errored.as_str(),
            pushed.as_str(),
            first.as_str()
        ]
    );
    assert_eq!(
        world.listed_as(VIEWER, &lint("rule_version=1.0")).await,
        [newest.as_str(), errored.as_str(), first.as_str()]
    );
    assert_eq!(
        world.listed_as(VIEWER, &lint("rule_status=FAIL")).await,
        [newest.as_str(), first.as_str()]
    );
    assert_eq!(
        world
            .listed_as(VIEWER, &lint("rule_version=2.0&rule_status=FAIL"))
            .await,
        Vec::<String>::new()
    );
    assert_eq!(
        world
            .listed_as(
                VIEWER,
                &lint("repository=github.com%2Facme%2Fa&execution_point=pre-push")
            )
            .await,
        [pushed.as_str()]
    );
    let page = world.listed_as(VIEWER, &lint("limit=2")).await;
    assert_eq!(page, [newest.as_str(), errored.as_str()]);
    assert_eq!(
        world
            .listed_as(VIEWER, &lint(&format!("limit=2&before={}", page[1])))
            .await,
        [pushed.as_str(), first.as_str()]
    );
    assert_eq!(
        world.listed_as(STRANGER, &lint("")).await,
        [hidden.as_str()]
    );
    assert_eq!(
        world
            .listed_as(VIEWER, "rule_source=&rule_path=&rule_id=lint")
            .await,
        Vec::<String>::new()
    );

    let failures = world.rule_failures(&lint(&period(-1, 0))).await;
    let named = failures["entries"][0]["failed_attestation"]
        .as_str()
        .expect("the newest failing attestation")
        .to_owned();
    assert_eq!(named, newest);
    assert!(
        world
            .listed_as(
                VIEWER,
                &lint("rule_status=FAIL&repository=github.com%2Facme%2Fa")
            )
            .await
            .contains(&named)
    );
}

// @verifies REQ-0068: a status without a rule, an incomplete, repeated or invalid rule parameter and an unknown status return 400.
#[tokio::test]
async fn the_attestation_list_rejects_a_malformed_rule_filter() {
    let world = World::start().await;
    for query in [
        "rule_status=FAIL".to_owned(),
        "rule_id=lint".to_owned(),
        format!("rule_source={RULES}&rule_id=lint"),
        lint("rule_status=fail"),
        lint("rule_status=FAIL&rule_status=PASS"),
        lint("rule_version=1"),
        lint("rule_id=test"),
        "rule_source=&rule_path=&rule_id=lint&rule_version=1.0".to_owned(),
        "rule_source=&rule_path=&rule_id=".to_owned(),
        lint("execution_point=pre-commit&rule_execution_point=pre-commit"),
    ] {
        assert_eq!(
            world
                .read_as(VIEWER, format!("/v1/attestations?{query}"))
                .await
                .0,
            400,
            "{query}"
        );
    }
}

/// The four states and null for no state, in the order of a compliance report day.
const STATES: [Option<&str>; 5] = [
    Some("in_order"),
    Some("to_fix"),
    Some("not_checked"),
    Some("exempt"),
    None,
];

/// The number of repositories in a state on a day of a compliance report, without history for
/// no state.
fn state_count(day: &Value, state: Option<&str>) -> i64 {
    match state {
        Some(state) => day["states"][state].as_i64().expect("a count"),
        None => day["without_history"].as_i64().expect("a count"),
    }
}

// @verifies REQ-0149: for every scope that is a set of repositories and every two days, the changes of state add up to the difference of the counts of the compliance report between the two days, read from the kept state as from the intervals, and a repository without a state on the first day is new.
#[tokio::test]
async fn the_state_changes_add_up_to_the_compliance_counts() {
    let world = day_world().await;
    world
        .status("acme/hidden", "current:FAIL", at(-4, 10))
        .await;
    world.close(Utc::now() - TimeDelta::days(3)).await;
    assert!(world.backfill().await);
    for query in DAY_QUERIES {
        for (first, last) in [(-15, 0), (-10, -6), (-6, -2), (-5, -1), (-3, 0), (0, 0)] {
            let query = format!("{query}&{}", period(first, last));
            let (kept, intervals) = world.kept_and_intervals("state-changes", &query).await;
            assert_eq!(kept, intervals, "{query}");
            let counts = world.report("compliance", &query).await;
            let days = counts["days"].as_array().expect("days");
            let (start, end) = (&days[0], &days[days.len() - 1]);
            assert_eq!(kept["repositories"], counts["repositories"], "{query}");
            for state in STATES {
                let moved: i64 = kept["transitions"]
                    .as_array()
                    .expect("transitions")
                    .iter()
                    .map(|t| {
                        let count = t["repositories"].as_i64().expect("a count");
                        i64::from(t["to"].as_str() == state) * count
                            - i64::from(t["from"].as_str() == state) * count
                    })
                    .sum();
                assert_eq!(
                    moved,
                    state_count(end, state) - state_count(start, state),
                    "{query}: {state:?}"
                );
            }
            assert!(
                !kept.to_string().contains("acme/hidden"),
                "an invisible repository is never named: {kept}"
            );
        }
    }
    let changes = world
        .report("state-changes", &format!("{ACME}&{}", period(-10, -6)))
        .await;
    assert_eq!(
        changes["entries"],
        json!([{ "repository": "github.com/acme/b", "from": null, "to": "not_checked" }]),
        "a repository without a state on the first day is new"
    );
}

// @verifies REQ-0149: the repositories that became to fix come first and then all by name, at most 500 with the total, and a policy or Rule Set scope is rejected.
#[tokio::test]
async fn the_state_changes_list_those_that_became_to_fix_first() {
    let mut world = World::start().await;
    let names: Vec<String> = (0..502).map(|n| format!("r{n:03}")).collect();
    let listed: Vec<(&str, &[i64], Value)> = names
        .iter()
        .map(|name| (name.as_str(), &[VIEWER][..], json!({})))
        .collect();
    world.sync("acme", &listed).await;
    sqlx::query(
        "insert into repository_state_intervals (repository_id, dimension, outcome, valid_from)
         select identify_repository('github.com/acme/' || name), 'status', 'current:PASS', $1
         from unnest($3::text[]) as name
         union all
         select identify_repository('github.com/acme/' || name), 'status', 'current:FAIL', $2
         from unnest($3::text[]) as name where name in ('r100', 'r500')",
    )
    .bind(at(-5, 10))
    .bind(at(-3, 10))
    .bind(&names[..501])
    .execute(&world.pool)
    .await
    .expect("record the states");
    let changes = world
        .report("state-changes", &format!("{ACME}&{}", period(-6, -2)))
        .await;
    assert_eq!(changes["repositories"], 502);
    assert_eq!(changes["total"], 501, "{}", changes["transitions"]);
    let entries = changes["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 500);
    let ordered: Vec<&str> = entries
        .iter()
        .map(|entry| entry["repository"].as_str().expect("a repository"))
        .collect();
    assert_eq!(
        &ordered[..3],
        [
            "github.com/acme/r100",
            "github.com/acme/r500",
            "github.com/acme/r000"
        ]
    );
    assert_eq!(ordered[499], "github.com/acme/r498");
    assert_eq!(
        changes["transitions"],
        json!([
            { "from": null, "to": "in_order", "repositories": 499 },
            { "from": null, "to": "to_fix", "repositories": 2 }
        ])
    );
    assert!(
        !ordered.contains(&"github.com/acme/r499"),
        "only the first 500 are listed"
    );
    for query in [
        format!(
            "policy_source={POLICY}&policy_path=.&policy_ref={REF}&{}",
            period(-6, 0)
        ),
        format!(
            "rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base&{}",
            period(-6, 0)
        ),
        format!("{ACME}&from={}", day(-6)),
        format!("{ACME}&{}", period(0, -1)),
    ] {
        assert_eq!(
            world.status_of("state-changes", &query).await,
            400,
            "{query}"
        );
    }
}

// @verifies REQ-0134: the point-in-time report names the check attestation in force at the end of the day: none before the first check, the older check on a day before a newer one arrived, and today the latest check of the repository overview; a repository the viewer cannot see names none.
#[tokio::test]
async fn the_point_in_time_report_names_the_check_in_force_then() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({})),
                ("hidden", &[STRANGER], json!({})),
            ],
        )
        .await;
    let older = world.attest("a", "check", &[]).await;
    world.attest("a", "pre-commit", &[]).await;
    let hidden = world.attest("hidden", "check", &[]).await;
    let newer = world.attest("a", "check", &[]).await;
    for (id, time) in [
        (&older, at(-5, 10)),
        (&hidden, at(-5, 10)),
        (&newer, at(-2, 10)),
    ] {
        sqlx::query("update attestations set received_at = $2 where id = $1::uuid")
            .bind(id)
            .bind(time)
            .execute(&world.pool)
            .await
            .expect("backdate the check");
    }
    sqlx::query("update attestations set received_at = $1 where execution_points = '{pre-commit}'")
        .bind(at(-1, 10))
        .execute(&world.pool)
        .await
        .expect("backdate the hook run");
    let check = |report: &Value| report["check"]["id"].clone();
    let on = |offset: i64| format!("repository=github.com/acme/a&date={}", day(offset));
    assert_eq!(
        world.report("point-in-time", &on(-6)).await["check"],
        Value::Null
    );
    let then = world.report("point-in-time", &on(-3)).await;
    assert_eq!(
        check(&then),
        json!(older),
        "a newer check had not arrived yet"
    );
    assert_eq!(then["check"]["commit"], sha('9'));
    assert_eq!(
        then["check"]["received_at"],
        format!("{}T10:00:00.000000Z", day(-5))
    );
    rebuild_current_state(&world.pool)
        .await
        .expect("rebuild the current state");
    let overview = world
        .read_as(VIEWER, "/v1/repositories/overview".to_owned())
        .await
        .1;
    let latest = overview["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .find(|r| r["repository"] == "github.com/acme/a")
        .expect("the repository")["latest_check"]
        .clone();
    let today = world.report("point-in-time", &on(0)).await;
    let time = |check: &Value| {
        DateTime::parse_from_rfc3339(check["received_at"].as_str().expect("a time"))
            .expect("a timestamp")
    };
    assert_eq!(time(&today["check"]), time(&latest));
    for field in ["id", "commit", "overall"] {
        assert_eq!(
            today["check"][field], latest[field],
            "today the latest check of the overview"
        );
    }
    assert_eq!(check(&today), json!(newer));
    let unseen = world
        .report(
            "point-in-time",
            &format!("repository=github.com/acme/hidden&date={}", day(0)),
        )
        .await;
    assert_eq!(unseen["check"], Value::Null);
}

impl World {
    /// The policies of acme as of the day `offset` days from today, read by `viewer` and checked
    /// against the schema.
    async fn policies_as_of(&self, viewer: i64, offset: i64) -> Value {
        let (status, body) = self
            .read_as(
                viewer,
                format!("/v1/policy-bindings/as-of?{ACME}&date={}", day(offset)),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        let errors: Vec<String> = validator("policies-as-of")
            .iter_errors(&body)
            .map(|error| error.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:?}: {body}");
        without_state(body)
    }
}

/// A policy of acme bound 35 days ago, removed 15 days ago and bound again 8 days ago, replaced
/// by a newer version 4 days ago, with a stage that starts 3 days ago and a waiver of acme/a that
/// ends 6 days ago and one of a repository the viewer cannot see.
async fn as_of_world() -> World {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({ "tier": "gold" })),
                ("hidden", &[STRANGER], json!({})),
            ],
        )
        .await;
    let waivers = json!([
        { "repository": "github.com/acme/a", "rule_set": set("base"),
          "reason": "Replaced next quarter.", "expires": day(-6).to_string() },
        { "repository": "github.com/acme/hidden", "rule_set": set("base"),
          "reason": "Archived soon.", "expires": day(20).to_string() }
    ]);
    world.register("1.0", policy("2.0", &waivers)).await;
    world.bind().await;
    world
        .backdate("policy_states", "registered_at", "true", at(-40, 0))
        .await;
    world
        .backdate("policy_binding_events", "occurred_at", "true", at(-35, 0))
        .await;
    let binding = json!({
        "sender": "cockpit",
        "owner": { "platform": "github", "host": "github.com", "owner": "acme" },
        "policy": { "source": POLICY, "path": ".", "ref": REF },
        "actor": ADMINISTRATOR.to_string(), "actor_name": "Ada"
    });
    world
        .submit("/v1/policy-bindings/remove", binding.clone())
        .await;
    world
        .backdate(
            "policy_binding_events",
            "occurred_at",
            "event = 'unbound'",
            at(-15, 0),
        )
        .await;
    world.submit("/v1/policy-bindings", binding).await;
    world
        .backdate(
            "policy_binding_events",
            "occurred_at",
            "id = (select max(id) from policy_binding_events)",
            at(-8, 0),
        )
        .await;
    world.register("1.1", policy("2.5", &json!([]))).await;
    world
        .backdate(
            "policy_states",
            "registered_at",
            "version = '1.1'",
            at(-4, 0),
        )
        .await;

    world
}

// @verifies REQ-0150: the policies of an organization as of a day follow a binding that is removed and made again, a version replaced, a stage that starts and a waiver that ends between two days, none before the first binding with the day since which bindings are recorded, and waivers name only visible repositories.
#[tokio::test]
async fn the_policies_of_an_organization_are_read_as_of_a_day() {
    let world = as_of_world().await;
    let none = json!({ "bindings_recorded_since": day(-35).to_string(), "policies": [] });
    assert_eq!(
        world.policies_as_of(VIEWER, -36).await,
        none,
        "before the first binding"
    );
    assert_eq!(
        world.policies_as_of(VIEWER, -12).await,
        none,
        "while unbound"
    );

    let stages = |base: &str, started_second: bool| {
        json!([
            { "date": day(-30).to_string(), "minimum_version": "1.0", "started": true },
            { "date": day(-3).to_string(), "minimum_version": base, "started": started_second }
        ])
    };
    let then = world.policies_as_of(VIEWER, -20).await;
    let policy_then = &then["policies"][0];
    assert_eq!(then["policies"].as_array().unwrap().len(), 1);
    assert_eq!(policy_then["version"], "1.0");
    assert_eq!(
        policy_then["classes"],
        json!([
            { "id": "everyone", "type": "all" },
            { "id": "gold", "type": "attribute", "name": "tier", "values": ["gold"] }
        ])
    );
    assert_eq!(
        policy_then["assignments"][0],
        json!({
            "position": 0, "set": set("base"), "classes": ["everyone"],
            "required_since": day(-30).to_string(),
            "stage": { "date": day(-30).to_string(), "minimum_version": "1.0" },
            "stages": stages("2.0", false)
        })
    );
    assert_eq!(
        policy_then["waivers"],
        json!([{ "repository": "github.com/acme/a", "set": set("base"),
                 "reason": "Replaced next quarter.", "expires": day(-6).to_string(),
                 "in_force": true }]),
        "only the waivers of visible repositories"
    );
    let rebound = world.policies_as_of(VIEWER, -5).await;
    assert_eq!(rebound["policies"][0]["version"], "1.0", "bound again");
    assert_eq!(
        rebound["policies"][0]["waivers"][0]["in_force"], false,
        "the waiver ended"
    );
    let replaced = world.policies_as_of(VIEWER, -3).await;
    assert_eq!(
        replaced["policies"][0]["version"], "1.1",
        "the newer version"
    );
    assert_eq!(replaced["policies"][0]["waivers"], json!([]));
    assert_eq!(
        replaced["policies"][0]["assignments"][0]["stage"],
        json!({ "date": day(-3).to_string(), "minimum_version": "2.5" }),
        "the stage that starts that day"
    );
    assert_eq!(
        replaced["policies"][0]["assignments"][0]["stages"],
        stages("2.5", true)
    );
}

/// The policies, classes and assignments that the summary and the read as of a day share, with
/// the next stage of each assignment as `next` takes it.
fn policy_outline(policies: &Value, next: impl Fn(&Value) -> Value) -> Vec<Value> {
    policies
        .as_array()
        .expect("policies")
        .iter()
        .map(|p| {
            let classes: Vec<Value> = p["classes"]
                .as_array()
                .expect("classes")
                .iter()
                .map(|c| json!([&c["id"], &c["type"]]))
                .collect();
            let assignments: Vec<Value> = p["assignments"]
                .as_array()
                .expect("assignments")
                .iter()
                .map(|g| {
                    json!([
                        &g["position"],
                        &g["set"],
                        &g["classes"],
                        &g["stage"],
                        next(g)
                    ])
                })
                .collect();
            json!({
                "policy": [&p["source"], &p["path"], &p["ref"], &p["version"]],
                "classes": classes,
                "assignments": assignments,
            })
        })
        .collect()
}

// @verifies REQ-0150: as of today the read states the policies, classes, assignments, stages in force and next stages of the policy compliance summary; a viewer who sees no repository of the owner reads none, and an invalid query is rejected.
#[tokio::test]
async fn the_policies_as_of_today_are_those_of_the_summary() {
    let world = as_of_world().await;
    let today = world.policies_as_of(VIEWER, 0).await;
    let (status, summary) = world
        .read_as(VIEWER, format!("/v1/policy-bindings/summary?{ACME}"))
        .await;
    assert_eq!(status, 200);
    let summarized = policy_outline(&summary["policies"], |g| {
        g["next"]
            .as_object()
            .map_or(Value::Null, |n| json!([&n["date"], &n["minimum_version"]]))
    });
    let as_of = policy_outline(&today["policies"], |g| {
        g["stages"]
            .as_array()
            .expect("stages")
            .iter()
            .find(|s| s["started"] == false)
            .map_or(Value::Null, |s| json!([&s["date"], &s["minimum_version"]]))
    });
    assert_eq!(as_of, summarized, "today the policies of the summary");
    assert_eq!(
        world.policies_as_of(STRANGER + 10, 0).await,
        json!({ "bindings_recorded_since": null, "policies": [] }),
        "a viewer who sees no repository of the owner"
    );
    for query in [
        format!("{ACME}&date={}", day(1)),
        ACME.to_owned(),
        format!("{ACME}&date={}&date={}", day(-1), day(-2)),
        format!("platform=github&host=github.com&date={}", day(-1)),
    ] {
        let (status, _) = world
            .read_as(VIEWER, format!("/v1/policy-bindings/as-of?{query}"))
            .await;
        assert_eq!(status, 400, "{query}");
    }
}

impl World {
    /// Records that `repository` used `version` of the Rule Set `base` from the day `first` to the
    /// day `last` from today, as the check ingest keeps it.
    async fn seen(&self, repository: &str, id: &str, version: &str, first: i64, last: i64) {
        sqlx::query(
            "insert into rule_set_versions_seen
                 (repository_id, rule_set_source, rule_set_path, rule_set_id, version, first_seen_at,
                  last_seen_at)
             values (identify_repository($1), $2, 'sets', $3, $4, $5, $6)",
        )
        .bind(format!("github.com/{repository}"))
        .bind(SETS)
        .bind(id)
        .bind(version)
        .bind(at(first, 10))
        .bind(at(last, 10))
        .execute(&self.pool)
        .await
        .expect("record the version seen");
    }
}

/// The versions of the Rule Set `base` as of the report, each with its first and last day and
/// its counts per day.
fn version_counts(report: &Value) -> Vec<(String, String, String, Vec<i64>)> {
    report["versions"]
        .as_array()
        .expect("versions")
        .iter()
        .map(|version| {
            let days = version["days"].as_array().expect("days");
            (
                version["version"].as_str().expect("version").to_owned(),
                version["first_seen"].as_str().expect("first").to_owned(),
                version["last_seen"].as_str().expect("last").to_owned(),
                days.iter()
                    .map(|day| day["repositories"].as_i64().expect("count"))
                    .collect(),
            )
        })
        .collect()
}

/// `count` days of `repositories`.
fn repeated(repositories: i64, count: usize) -> Vec<i64> {
    vec![repositories; count]
}

// @verifies REQ-0151: the versions of a Rule Set that visible repositories used in a period, counted per day from the first to the last day each repository was seen with a version, with A.B and A.B.0 as one version: a repository that moves to the next version counts for both on the day it moves, two repositories on different versions, a version no longer used, and only visible repositories.
#[tokio::test]
async fn the_rule_set_versions_count_the_repositories_that_used_each_per_day() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[VIEWER], json!({})),
                ("b", &[VIEWER], json!({})),
                ("c", &[VIEWER], json!({})),
                ("hidden", &[STRANGER], json!({})),
            ],
        )
        .await;
    world.seen("acme/a", "base", "1.0", -20, -10).await;
    world.seen("acme/a", "base", "1.1", -10, -1).await;
    world.seen("acme/b", "base", "1.1.0", -15, 0).await;
    world.seen("acme/c", "base", "0.9", -30, -25).await;
    world.seen("acme/hidden", "base", "2.0", -5, 0).await;
    world.seen("acme/c", "other", "3.0", -20, 0).await;
    let query = |first: i64, last: i64| {
        format!(
            "rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base&{}",
            period(first, last)
        )
    };
    let report = world.report("rule-set-versions", &query(-20, 0)).await;
    assert_eq!(report["set"], set("base"));
    assert_eq!(
        report["versions"][0]["days"][0]["date"],
        day(-20).to_string()
    );
    let mut moved = repeated(0, 5);
    moved.extend(repeated(1, 5));
    moved.extend(repeated(2, 10));
    moved.push(1);
    let mut left = repeated(1, 11);
    left.extend(repeated(0, 10));
    assert_eq!(
        version_counts(&report),
        [
            (
                "1.0".to_owned(),
                day(-20).to_string(),
                day(-10).to_string(),
                left
            ),
            (
                "1.1.0".to_owned(),
                day(-15).to_string(),
                day(0).to_string(),
                moved
            ),
        ],
        "a moves from 1.0 to 1.1 ten days ago and counts for both that day, b uses 1.1.0, \
         which is 1.1, and the version of the hidden repository is not listed"
    );

    let mut used = repeated(1, 6);
    used.extend(repeated(0, 4));
    assert_eq!(
        version_counts(&world.report("rule-set-versions", &query(-30, -21)).await),
        [(
            "0.9".to_owned(),
            day(-30).to_string(),
            day(-25).to_string(),
            used
        )],
        "a version no longer used"
    );
    let (status, hidden) = world
        .read_as(
            STRANGER,
            format!("/v1/reports/rule-set-versions?{}", query(-20, 0)),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        version_counts(&hidden),
        [
            ("2.0".to_owned(), day(-5).to_string(), day(0).to_string(), {
                let mut counts = repeated(0, 15);
                counts.extend(repeated(1, 6));
                counts
            })
        ]
    );
    for query in [
        format!("repository=github.com/acme/a&{}", period(-20, 0)),
        format!("{ACME}&{}", period(-20, 0)),
        format!("all=true&{}", period(-20, 0)),
        format!(
            "rule_set_source={SETS}&rule_set_path=sets&{}",
            period(-20, 0)
        ),
        query(-20, 1),
        query(0, -20),
        format!("{}&outcomes=all", query(-20, 0)),
    ] {
        assert_eq!(
            world.status_of("rule-set-versions", &query).await,
            400,
            "{query}"
        );
    }
}

/// The repositories and outcomes of the intervals that a violation report lists, in its order.
fn listed_outcomes(report: &Value) -> Vec<(String, String)> {
    report["violations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|entry| {
            (
                entry["repository"].as_str().expect("repository").to_owned(),
                entry["outcome"].as_str().expect("outcome").to_owned(),
            )
        })
        .collect()
}

// @verifies REQ-0132: with `outcomes=unmet` the violation report lists the intervals of every outcome that leaves a required Rule Set unmet for one repository, one organization and a class within one organization, exactly those of `outcomes=all` without met and waived for one repository, only of visible repositories, and refuses the value for every scope that is not bounded by one organization.
#[tokio::test]
async fn the_violation_report_lists_every_unmet_outcome_within_one_organization() {
    let world = class_world().await;
    for (offset, outcome) in [
        (-8, "outdated"),
        (-6, "missing"),
        (-4, "no_evidence"),
        (-3, "waived"),
        (-2, "met"),
    ] {
        world
            .outcome("acme/b", "base", outcome, at(offset, 10))
            .await;
    }
    world
        .outcome("acme/hidden", "base", "failing", at(-9, 10))
        .await;
    // The bindings of today record the state of every repository then, so the period ends before.
    let unmet = |scope: String| format!("{scope}&{}&outcomes=unmet", period(-12, -1));
    let owned = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(repository, outcome)| {
                (format!("github.com/{repository}"), (*outcome).to_owned())
            })
            .collect()
    };

    let organization = world.report("violations", &unmet(ACME.to_owned())).await;
    assert_eq!(
        listed_outcomes(&organization),
        owned(&[
            ("acme/b", "no_evidence"),
            ("acme/b", "missing"),
            ("acme/b", "outdated"),
            ("acme/a", "failing"),
        ]),
        "every unmet outcome of acme, newest first, without met, waived, the hidden repository \
         and the other owner"
    );
    let class_of_acme = world
        .report("violations", &unmet(format!("{}&{ACME}", class("gold"))))
        .await;
    assert_eq!(
        listed_outcomes(&class_of_acme),
        owned(&[("acme/a", "failing")])
    );
    assert_eq!(
        listed_outcomes(
            &world
                .report(
                    "violations",
                    &unmet(format!("{}&{ACME}", class("everyone")))
                )
                .await
        ),
        listed_outcomes(&organization)
    );

    let repository = |outcomes: &str| {
        format!(
            "repository=github.com/acme/b&{}&outcomes={outcomes}",
            period(-12, -1)
        )
    };
    let mut all = world.report("violations", &repository("all")).await;
    all["violations"]
        .as_array_mut()
        .expect("violations")
        .retain(|entry| entry["outcome"] != "met" && entry["outcome"] != "waived");
    assert_eq!(world.report("violations", &repository("unmet")).await, all);

    for scope in [
        "all=true".to_owned(),
        "mine=true".to_owned(),
        "property=tier&value=gold".to_owned(),
        class("gold"),
        format!("policy_source={POLICY}&policy_path=.&policy_ref={REF}"),
        format!("rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base"),
    ] {
        assert_eq!(
            world.status_of("violations", &unmet(scope.clone())).await,
            400,
            "{scope}"
        );
    }
    assert_eq!(
        world
            .status_of(
                "violations",
                &format!("{ACME}&{}&outcomes=all", period(-12, -1))
            )
            .await,
        400
    );
}

/// A sync of acme completed at `completed_at`, listing each repository with the viewer's
/// permission and whether it is archived; a repository it omits is marked gone.
async fn sync_acme(
    world: &World,
    completed_at: DateTime<Utc>,
    repositories: &[(&str, &str, bool)],
) {
    let entries: Vec<Value> = repositories
        .iter()
        .map(|(name, permission, archived)| {
            inventory_entry(
                name,
                *archived,
                &access("all", completed_at, &[user(VIEWER, permission, false)]),
            )
        })
        .collect();
    let mut body = sync_body("acme/*", completed_at, &entries, &[]);
    body["owner_administrators"] =
        json!({ "coverage": "known", "read_at": completed_at, "users": [ADMINISTRATOR] });
    let (status, receipt) = post_sync_body(world.address, &body).await;
    assert_eq!(status, 204, "{receipt}");
}

/// The state of an entry of the repository overview, derived in the order of REQ-0144.
fn overview_state(entry: &Value) -> &'static str {
    let unmet = ["failing", "outdated", "missing"]
        .contains(&entry["policy"]["outcome"].as_str().unwrap_or_default());
    let verdict = entry["latest_check"]["overall"]
        .as_str()
        .unwrap_or_default();
    let monitoring = entry["monitoring"].as_str().unwrap_or_default();
    match entry["state"].as_str().unwrap_or_default() {
        _ if monitoring == "ignored" => "exempt",
        _ if unmet || verdict == "FAIL" || verdict == "ERROR" => "to_fix",
        state
            if state == "never_integrated"
                || state == "unknown"
                || (state == "overdue" && monitoring != "lenient") =>
        {
            "not_checked"
        }
        _ => "in_order",
    }
}

/// The number of repositories per state, from the overview entries that `keep` selects.
fn overview_states(overview: &Value, keep: impl Fn(&Value) -> bool) -> Value {
    let mut states = json!({ "in_order": 0, "to_fix": 0, "not_checked": 0, "exempt": 0 });
    for entry in overview["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .filter(|entry| keep(entry))
    {
        let state = overview_state(entry);
        states[state] = json!(states[state].as_i64().expect("a count") + 1);
    }
    states
}

/// Acme with the viewer's repositories `a` and `b`, `c` that the viewer only reads, the archived
/// `old` and `gone`, which the second sync omits, with a check of `a`, `old` and `gone`, and the
/// kept state backfilled.
async fn archived_world() -> World {
    let world = World::start().await;
    let first = sync_now() - TimeDelta::hours(2);
    sync_acme(
        &world,
        first,
        &[
            ("a", "push", false),
            ("b", "push", false),
            ("c", "pull", false),
            ("old", "push", true),
            ("gone", "push", false),
        ],
    )
    .await;
    for repository in ["a", "old", "gone"] {
        world.attest(repository, "check", &[]).await;
    }
    sync_acme(
        &world,
        first + TimeDelta::hours(1),
        &[
            ("a", "push", false),
            ("b", "push", false),
            ("c", "pull", false),
            ("old", "push", true),
        ],
    )
    .await;
    let gone: bool = sqlx::query_scalar(
        "select gone_at is not null from repository_inventory where name = 'gone'",
    )
    .fetch_one(&world.pool)
    .await
    .expect("read the inventory");
    assert!(gone, "the second sync marks the omitted repository gone");
    rebuild_current_state(&world.pool)
        .await
        .expect("rebuild the current state");
    world.close(Utc::now()).await;
    assert!(world.backfill().await);

    world
}

// @verifies REQ-0130, REQ-0186: without `include_archived` and with it, the states the compliance report counts on its last day equal those of the repository overview's entries for every visible repository, one organization, the viewer's own and both, from the kept rows and from the intervals, with an archived repository that has a recorded state and a deleted repository, which counts on neither side.
#[tokio::test]
async fn the_compliance_report_counts_the_states_of_the_overview() {
    let world = archived_world().await;
    let mine = |entry: &Value| {
        ["push", "maintain", "admin"]
            .contains(&entry["viewer_permission"].as_str().unwrap_or_default())
    };
    for include_archived in [false, true] {
        let (status, overview) = world
            .read_as(
                VIEWER,
                format!("/v1/repositories/overview?include_archived={include_archived}"),
            )
            .await;
        assert_eq!(status, 200);
        let listed: Vec<&str> = overview["repositories"]
            .as_array()
            .expect("repositories")
            .iter()
            .map(|entry| entry["repository"].as_str().expect("repository"))
            .collect();
        assert!(
            !listed.contains(&"github.com/acme/gone"),
            "the overview leaves out the deleted repository"
        );
        assert_eq!(listed.contains(&"github.com/acme/old"), include_archived);
        for (scope, own) in [
            ("all=true", false),
            (ACME, false),
            ("mine=true", true),
            (&format!("{ACME}&mine=true"), true),
        ] {
            let query = format!(
                "{scope}&{}&include_archived={include_archived}",
                period(-1, 0)
            );
            let (kept, intervals) = world.kept_and_intervals("compliance", &query).await;
            assert_eq!(kept, intervals, "{query}");
            let last = kept["days"]
                .as_array()
                .expect("days")
                .last()
                .expect("today");
            assert_eq!(
                last["states"],
                overview_states(&overview, |entry| !own || mine(entry)),
                "{query}"
            );
            assert_eq!(last["without_history"], 0, "{query}");
        }
    }
}

// @verifies REQ-0130: every report over a scope leaves out the repositories archived today unless `include_archived=true`, which counts them as before, also the versions of a Rule Set, and a malformed value or the parameter on the point in time report is refused.
#[tokio::test]
async fn the_reports_leave_out_archived_repositories_by_default() {
    let world = archived_world().await;
    let named = |report: &Value| report.to_string().contains("acme/old");
    let without = format!("{ACME}&{}", period(-1, 0));
    let with = format!("{without}&include_archived=true");
    for report in [
        "compliance",
        "violations",
        "exemptions",
        "rule-effectiveness",
        "hook-friction",
        "hook-coverage",
        "releases",
        "state-changes",
    ] {
        let default = world.report(report, &without).await;
        assert!(!named(&default), "{report}: {default}");
        assert_eq!(
            world
                .report(report, &format!("{without}&include_archived=false"))
                .await,
            default,
            "{report}"
        );
        let included = world.report(report, &with).await;
        if let Some(repositories) = default["repositories"].as_i64() {
            assert_eq!(included["repositories"], repositories + 1, "{report}");
        }
    }
    assert!(
        named(&world.report("state-changes", &with).await),
        "the archived repository got its state today"
    );
    world.seen("acme/old", "base", "1.0", -1, 0).await;
    let versions = |extra: &str| {
        format!(
            "rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base&{}{extra}",
            period(-1, 0)
        )
    };
    assert_eq!(
        world.report("rule-set-versions", &versions("")).await["versions"],
        json!([])
    );
    assert_eq!(
        version_counts(
            &world
                .report("rule-set-versions", &versions("&include_archived=true"))
                .await
        ),
        [(
            "1.0".to_owned(),
            day(-1).to_string(),
            day(0).to_string(),
            vec![1, 1]
        )]
    );
    assert_eq!(
        world
            .status_of("compliance", &format!("{without}&include_archived=yes"))
            .await,
        400
    );
    assert_eq!(
        world
            .status_of(
                "point-in-time",
                &format!(
                    "repository=github.com/acme/old&date={}&include_archived=true",
                    day(0)
                )
            )
            .await,
        400,
        "the point in time report names one repository and takes no such parameter"
    );
}

// @verifies REQ-0149: a change of the head between current and overdue while monitoring is lenient is no change of state, while the same change without the mode is, and the changes still add up to the difference of the compliance counts, from the kept state as from the intervals.
#[tokio::test]
async fn the_state_changes_leave_out_an_overdue_head_under_lenient_monitoring() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("lenient", &[VIEWER], json!({})),
                ("full", &[VIEWER], json!({})),
            ],
        )
        .await;
    for repository in ["acme/lenient", "acme/full"] {
        world.status(repository, "current:PASS", at(-10, 10)).await;
        world.status(repository, "overdue:PASS", at(-3, 10)).await;
    }
    world
        .monitoring("acme/lenient", Some("lenient"), at(-10, 10))
        .await;
    world.close(Utc::now()).await;
    assert!(world.backfill().await);
    let query = format!("{ACME}&{}", period(-6, -1));
    let (changes, from_intervals) = world.kept_and_intervals("state-changes", &query).await;
    assert_eq!(changes, from_intervals);
    assert_eq!(
        changes["entries"],
        json!([{ "repository": "github.com/acme/full", "from": "in_order", "to": "not_checked" }]),
        "the leniently monitored repository stays in order"
    );
    let compliance = world.report("compliance", &query).await;
    let days = compliance["days"].as_array().expect("days");
    let (first, last) = (&days[0], days.last().expect("the last day"));
    assert_eq!(last["states"]["in_order"], 1);
    assert_eq!(last["states"]["exempt"], 0);
    for state in STATES {
        let gained: i64 = changes["transitions"]
            .as_array()
            .expect("transitions")
            .iter()
            .map(|t| {
                let count = t["repositories"].as_i64().expect("a count");
                i64::from(t["to"].as_str() == state) * count
                    - i64::from(t["from"].as_str() == state) * count
            })
            .sum();
        assert_eq!(
            gained,
            state_count(last, state) - state_count(first, state),
            "{state:?}"
        );
    }
}

/// The outcomes of the Rule Sets `failing` and `met` on each day of a compliance report.
fn failing_and_met(days: &Value) -> Vec<(i64, i64)> {
    days.as_array()
        .expect("days")
        .iter()
        .map(|day| {
            (
                day["outcomes"]["failing"].as_i64().expect("a count"),
                day["outcomes"]["met"].as_i64().expect("a count"),
            )
        })
        .collect()
}

// @verifies REQ-0131: for a scope that is a set of repositories, the outcomes of a day count no Rule Set of a repository ignored at the end of that day, in total and per owner, from the kept rows and the intervals alike, while monitoring, states and statuses still count it; it counts again once it returns to full monitoring, and policy and Rule Set scopes still count it.
#[tokio::test]
async fn the_outcomes_leave_out_the_rule_sets_of_ignored_repositories() {
    let mut world = World::start().await;
    world
        .sync(
            "acme",
            &[("a", &[VIEWER], json!({})), ("b", &[VIEWER], json!({}))],
        )
        .await;
    world.register("1.0", policy("2.0", &json!([]))).await;
    world.bind().await;
    world
        .backdate("policy_binding_events", "occurred_at", "true", at(-35, 0))
        .await;
    for repository in ["acme/a", "acme/b"] {
        world.status(repository, "current:PASS", at(-10, 10)).await;
        world.outcome(repository, "base", "met", at(-10, 10)).await;
    }
    world.outcome("acme/a", "base", "failing", at(-9, 10)).await;
    world.outcome("acme/a", "extra", "met", at(-10, 10)).await;
    world
        .monitoring("acme/a", Some("ignored"), at(-6, 10))
        .await;
    world.monitoring("acme/a", None, at(-3, 10)).await;
    world.close(Utc::now()).await;
    assert!(world.backfill().await);

    let query = format!("{ACME}&{}", period(-8, -1));
    let (kept, intervals) = world.kept_and_intervals("compliance", &query).await;
    assert_eq!(kept, intervals);
    assert_eq!(
        failing_and_met(&kept["days"]),
        [
            (1, 2),
            (1, 2),
            (0, 1),
            (0, 1),
            (0, 1),
            (1, 2),
            (1, 2),
            (1, 2)
        ],
        "a counts up to the day before it is ignored and again from the day it returns"
    );
    assert_eq!(kept["owners"][0]["days"], kept["days"]);
    for day in &kept["days"].as_array().expect("days")[2..5] {
        assert_eq!(day["monitoring"]["ignored"], 1, "{day}");
        assert_eq!(day["states"]["exempt"], 1, "{day}");
        assert_eq!(day["statuses"]["current"], 2, "{day}");
    }
    let (_, without_a) = world
        .kept_and_intervals(
            "compliance",
            &format!("repository=github.com/acme/b&{}", period(-8, -1)),
        )
        .await;
    assert_eq!(
        failing_and_met(&without_a["days"]),
        vec![(0, 1); 8],
        "b alone"
    );

    for scope in [
        format!("policy_source={POLICY}&policy_path=.&policy_ref={REF}"),
        format!("rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base"),
    ] {
        let report = world
            .report("compliance", &format!("{scope}&{}", period(-8, -1)))
            .await;
        assert_eq!(
            failing_and_met(&report["days"]),
            vec![(1, 1); 8],
            "{scope} still counts the ignored repository"
        );
    }
}
