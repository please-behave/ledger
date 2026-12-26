mod support {
    pub mod envelope;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod policy_states;
    pub mod postgres;
    pub mod read_schema;
    pub mod rebuilt_current_state;
    pub mod registered_checks;
    pub mod registered_rules;
}

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use ledger::http;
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
use support::read_schema::read_validator;
use support::rebuilt_current_state::rebuild_current_state;
use support::registered_checks::{RegisteredCheck, attestation_envelope};
use tokio::net::TcpListener;

const POLICY: &str = "github.com/governance/policies";
const SETS: &str = "github.com/standards/sets";
const REF: &str = "refs/heads/main";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const VIEWER: i64 = 1;
const STRANGER: i64 = 2;
const ADMINISTRATOR: i64 = 5;

fn day(offset: i64) -> NaiveDate {
    Utc::now().date_naive() + TimeDelta::days(offset)
}

fn at(offset: i64, hour: u32) -> DateTime<Utc> {
    day(offset)
        .and_hms_opt(hour, 0, 0)
        .expect("a valid hour")
        .and_utc()
}

fn set(id: &str) -> Value {
    json!({ "source": SETS, "path": "sets", "id": id })
}

fn sha(digit: char) -> String {
    digit.to_string().repeat(40)
}

/// The major, minor and patch of a version, for comparing versions as the policies do.
fn version_key(version: &str) -> Vec<u64> {
    let mut parts: Vec<u64> = version
        .split('.')
        .map(|part| part.parse().unwrap())
        .collect();
    parts.resize(3, 0);
    parts
}

/// A synced repository: its name, its viewers with their permission and its properties.
type Synced<'a> = (&'a str, &'a [(i64, &'a str)], Value);

struct World {
    pool: PgPool,
    address: SocketAddr,
    check: RegisteredCheck,
    _database: support::migrated::TestDatabase,
}

impl World {
    async fn start() -> Self {
        let database = migrated_postgres().await;
        let pool = migrated_pool(&database).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        let rule = json!({
            "source": "github.com/standards/rules", "path": "checks", "id": "lint",
            "version": "1.0", "kind": "check"
        });
        let check = RegisteredCheck::seed(&pool, rule, COMMIT).await;
        Self {
            pool,
            address,
            check,
            _database: database,
        }
    }

    /// A sync of the owner with the viewers, their permission and the properties per repository.
    async fn sync(&self, owner: &str, repositories: &[Synced<'_>]) {
        let completed_at = sync_now() - TimeDelta::hours(1);
        let entries: Vec<Value> = repositories
            .iter()
            .map(|(name, viewers, properties)| {
                let mut users: Vec<Value> = viewers
                    .iter()
                    .map(|(viewer, permission)| user(*viewer, permission, false))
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
        assert!((200..300).contains(&status), "{status} {body}");
    }

    async fn register_sets(&self, sets: &[(&str, &str)]) {
        let sets: Vec<Value> = sets
            .iter()
            .map(|(id, version)| {
                json!({
                    "source": SETS, "path": "sets", "id": id, "version": version,
                    "definition": {}, "members": [self.check.member(true)]
                })
            })
            .collect();
        self.submit(
            "/v1/rule-set-registrations",
            json!({ "sender": "ci", "commit": COMMIT, "sets": sets }),
        )
        .await;
    }

    async fn register_policy(&self, document: Value) {
        let mut document = document;
        document["kind"] = json!("please-behave/policy");
        document["format"] = json!(2);
        document["version"] = json!("1.0");
        self.submit(
            "/v1/policy-registrations",
            json!({
                "sender": POLICY, "ref": REF,
                "policies": [{
                    "source": POLICY, "path": ".", "version": "1.0", "commit": COMMIT,
                    "document": document
                }]
            }),
        )
        .await;
        self.submit(
            "/v1/policy-bindings",
            json!({
                "sender": "cockpit",
                "owner": { "platform": "github", "host": "github.com", "owner": "acme" },
                "policy": { "source": POLICY, "path": ".", "ref": REF },
                "actor": ADMINISTRATOR.to_string(), "actor_name": "Ada"
            }),
        )
        .await;
        for (statement, time) in [
            ("update policy_states set registered_at = $1", at(-40, 0)),
            (
                "update policy_binding_events set occurred_at = $1",
                at(-35, 0),
            ),
            (
                "update repository_property_history set observed_at = $1",
                at(-20, 0),
            ),
        ] {
            sqlx::query(statement)
                .bind(time)
                .execute(&self.pool)
                .await
                .expect("backdate");
        }
    }

    /// A recorded status of the repository since `from`, so that its state is known from then.
    async fn recorded(&self, repository: &str, from: DateTime<Utc>) {
        sqlx::query(
            "insert into repository_state_intervals (repository_id, dimension, outcome, valid_from)
             values (identify_repository($1), 'status', 'current:PASS', $2)",
        )
        .bind(repository)
        .bind(from)
        .execute(&self.pool)
        .await
        .expect("record the status");
    }

    /// A check attestation of the commit that binds the Rule Sets with the lint check passing
    /// when `passing`.
    async fn check(&self, repository: &str, commit: &str, sets: &[(&str, &str)], passing: bool) {
        let status = if passing { "PASS" } else { "FAIL" };
        let mut report = attestation_envelope(
            repository,
            &["check"],
            commit,
            std::slice::from_ref(&self.check),
            &[status],
        );
        report["attestation"]["rule_sets"] = sets
            .iter()
            .map(|(id, version)| {
                json!({
                    "source": SETS, "path": "sets", "id": id, "version": version,
                    "execution_points": ["check"]
                })
            })
            .collect();
        self.submit("/v1/attestations", report).await;
    }

    async fn release(&self, repository: &str, version: &str, commit: &str, time: DateTime<Utc>) {
        self.submit(
            "/v1/facts/releases",
            json!({
                "repository": repository, "version": version, "commit": commit,
                "sender": "release-ci", "auth_method": "api_key"
            }),
        )
        .await;
        sqlx::query(
            "update release_facts set received_at = $3 where repository = $1 and version = $2",
        )
        .bind(repository)
        .bind(version)
        .bind(time)
        .execute(&self.pool)
        .await
        .expect("backdate the release");
        rebuild_current_state(&self.pool)
            .await
            .expect("rebuild the latest releases");
    }

    /// A deployment of the version or commit in `reported` to the target of `ops`.
    async fn deploy(&self, repository: &str, target: &str, reported: Value, time: DateTime<Utc>) {
        self.submit(
            "/v1/target-registrations",
            json!({ "sender": "ops", "targets": [{ "name": target }] }),
        )
        .await;
        let mut fact = json!({
            "target": target, "repository": repository, "sender": "ops", "auth_method": "api_key"
        });
        fact.as_object_mut()
            .expect("a fact")
            .extend(reported.as_object().expect("a reference").clone());
        self.submit("/v1/facts/deployments", fact).await;
        sqlx::query(
            "update deployment_events set received_at = $1
             where id = (select max(id) from deployment_events)",
        )
        .bind(time)
        .execute(&self.pool)
        .await
        .expect("backdate the deployment");
        rebuild_current_state(&self.pool)
            .await
            .expect("rebuild the current deployments");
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

    async fn read(&self, path: String) -> Value {
        let (status, body) = self.read_as(VIEWER, path.clone()).await;
        assert_eq!(status, 200, "{path}: {body}");
        let schema = match path.split('?').next().unwrap() {
            "/v1/reports/releases" => Some("releases-report"),
            "/v1/releases/detail" => Some("release"),
            "/v1/repositories/commit-verdict" => Some("commit-verdict"),
            "/v1/repositories/overview" => Some("repository-overview"),
            "/v1/reports/deployments" => Some("deployments-report"),
            "/v1/deployments" => Some("deployments"),
            "/v1/releases" | "/v1/releases/latest" => Some("releases"),
            _ => None,
        };
        if let Some(schema) = schema {
            let errors: Vec<String> = read_validator(schema)
                .iter_errors(&body)
                .map(|error| error.to_string())
                .collect();
            assert!(errors.is_empty(), "{path}: {errors:?}: {body}");
        }
        body
    }

    async fn releases(&self, query: &str) -> Value {
        self.read(format!("/v1/reports/releases?{query}")).await
    }
}

/// Five releases of acme/a and acme/b over several days, with every verdict.
async fn release_world() -> World {
    let world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[(VIEWER, "push")], json!({ "tier": "gold" })),
                ("b", &[(VIEWER, "pull")], json!({})),
                ("hidden", &[(STRANGER, "pull")], json!({})),
            ],
        )
        .await;
    world
        .register_sets(&[("base", "1.0"), ("base", "2.0"), ("gold", "1.0")])
        .await;
    world
        .register_policy(json!({
            "classes": {
                "everyone": { "type": "all" },
                "gold": { "type": "attribute", "name": "tier", "values": ["gold"] }
            },
            "assignments": [
                { "rule_set": set("base"), "classes": ["everyone"],
                  "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" },
                             { "date": day(-3).to_string(), "minimum_version": "2.0" }] },
                { "rule_set": set("gold"), "classes": ["gold"],
                  "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" }] }
            ],
            "waivers": [{
                "repository": "github.com/acme/b", "rule_set": set("base"),
                "reason": "Replaced next quarter.", "expires": day(-5).to_string()
            }]
        }))
        .await;
    for repository in ["a", "b", "hidden"] {
        world
            .recorded(&format!("github.com/acme/{repository}"), at(-25, 0))
            .await;
    }
    let (a, b) = ("github.com/acme/a", "github.com/acme/b");
    world
        .check(a, &sha('1'), &[("base", "1.0"), ("gold", "1.0")], true)
        .await;
    world
        .check(a, &sha('2'), &[("base", "2.0"), ("gold", "1.0")], true)
        .await;
    world.check(b, &sha('3'), &[("base", "1.0")], false).await;
    world
        .check("github.com/acme/hidden", &sha('5'), &[], true)
        .await;
    world.release(a, "v1", &sha('1'), at(-10, 9)).await;
    world.release(a, "v2", &sha('1'), at(-3, 1)).await;
    world.release(a, "v3", &sha('2'), at(-3, 2)).await;
    world.release(b, "v1", &sha('3'), at(-10, 9)).await;
    world.release(b, "v2", &sha('3'), at(-4, 9)).await;
    world.release(b, "v3", &sha('4'), at(-2, 9)).await;
    world
        .release("github.com/acme/hidden", "v1", &sha('5'), at(-2, 9))
        .await;
    world
}

// @verifies REQ-0089, REQ-0108, REQ-0133, REQ-0134, REQ-0141, REQ-0147, REQ-0150: a state without a version is evaluated, and every read that names a policy state names it with its registration, commit and time and a null version.
#[tokio::test]
async fn every_read_names_a_state_without_a_version() {
    let world = World::start().await;
    world
        .sync("acme", &[("a", &[(VIEWER, "push")], json!({}))])
        .await;
    world
        .sync(
            "governance",
            &[("policies", &[(VIEWER, "pull")], json!({}))],
        )
        .await;
    world.register_sets(&[("base", "1.0")]).await;
    let mut document = json!({
        "classes": { "everyone": { "type": "all" } },
        "assignments": [{
            "rule_set": set("base"), "classes": ["everyone"],
            "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" }]
        }]
    });
    world.register_policy(document.clone()).await;
    document["kind"] = json!("please-behave/policy");
    document["format"] = json!(2);
    document["waivers"] = json!([{
        "repository": "github.com/acme/a", "rule_set": set("base"),
        "reason": "Replaced next quarter.", "expires": day(10).to_string()
    }]);
    let state_commit = sha('9');
    world
        .submit(
            "/v1/policy-registrations",
            json!({
                "sender": POLICY, "ref": REF,
                "policies": [{
                    "source": POLICY, "path": ".", "commit": state_commit, "document": document
                }]
            }),
        )
        .await;
    let a = "github.com/acme/a";
    world.check(a, &sha('1'), &[("base", "1.0")], true).await;
    world.recorded(a, at(-25, 0)).await;
    world.release(a, "v1", &sha('1'), Utc::now()).await;

    let history = world
        .read(format!(
            "/v1/policy-registrations?source={POLICY}&path=.&ref={REF}"
        ))
        .await;
    let current = history["current"].clone();
    assert_eq!(history["registrations"][0]["registration"], current);
    let named = |policy: &Value| {
        assert_eq!(policy.get("version"), Some(&Value::Null), "{policy}");
        assert_eq!(policy["registration"], current, "{policy}");
        assert_eq!(policy["commit"], state_commit, "{policy}");
        assert!(policy["registered_at"].is_string(), "{policy}");
    };
    named(
        &world
            .read(format!(
                "/v1/policy-registrations/detail?source={POLICY}&path=.&ref={REF}&registration={}",
                current.as_str().expect("a registration")
            ))
            .await,
    );
    let owner = "platform=github&host=github.com&owner=acme";
    let bindings = world.read(format!("/v1/policy-bindings?{owner}")).await;
    named(&bindings["bindings"][0]["registration"]);
    let summary = world
        .read(format!("/v1/policy-bindings/summary?{owner}"))
        .await;
    named(&summary["policies"][0]);
    assert_eq!(
        summary["policies"][0]["assignments"][0]["outcomes"]["waived"],
        1
    );
    let as_of = world
        .read(format!("/v1/policy-bindings/as-of?{owner}&date={}", day(0)))
        .await;
    named(&as_of["policies"][0]);
    let detail = world
        .read(format!("/v1/repositories/policy?repository={a}"))
        .await;
    named(&detail["sets"][0]["minimum"]["policy"]);
    named(&detail["sets"][0]["waiver"]["policy"]);
    let point = world
        .read(format!(
            "/v1/reports/point-in-time?repository={a}&date={}",
            day(0)
        ))
        .await;
    named(&point["policies"][0]);
    named(&point["sets"][0]["policy"]);
    let release = world
        .read(format!("/v1/releases/detail?repository={a}&version=v1"))
        .await;
    named(&release["verdict"]["sets"][0]["policy"]);
    let exemptions = world
        .read(format!(
            "/v1/reports/exemptions?repository={a}&from={}&to={}",
            day(-1),
            day(0)
        ))
        .await;
    named(&exemptions["exemptions"][0]["waiver"]["policy"]);
}

/// The verdict that the point-in-time report of the repository on the day of the release and
/// the compliance of the release commit state together.
async fn point_in_time_verdict(world: &World, release: &Value) -> Value {
    let repository = release["repository"].as_str().unwrap();
    let commit = release["commit"].as_str().unwrap();
    let day = &release["received_at"].as_str().unwrap()[..10];
    let report = world
        .read(format!(
            "/v1/reports/point-in-time?repository={repository}&date={day}"
        ))
        .await;
    let evidence = world
        .read(format!(
            "/v1/repositories/commit-evidence?repository={repository}&commit={commit}"
        ))
        .await;
    if report["history"] == false || evidence["evidence"].is_null() {
        return json!({ "state": "not_knowable", "required": null, "met": null, "waived": null });
    }
    let sets = report["sets"].as_array().unwrap();
    let waived = sets.iter().filter(|s| !s["waiver"].is_null()).count();
    let met = sets
        .iter()
        .filter(|s| s["waiver"].is_null())
        .filter(|s| {
            evidence["evidence"]["rule_sets"]
                .as_array()
                .unwrap()
                .iter()
                .any(|bound| {
                    bound["id"] == s["set"]["id"]
                        && bound["complete"] == true
                        && version_key(bound["version"].as_str().unwrap())
                            >= version_key(s["minimum_version"].as_str().unwrap())
                })
        })
        .count();
    let state = if met + waived == sets.len() {
        "full"
    } else {
        "not_full"
    };
    json!({ "state": state, "required": sets.len(), "met": met, "waived": waived })
}

fn verdicts(entries: &Value) -> Vec<(String, String, Value)> {
    entries
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["repository"].as_str().unwrap().to_owned(),
                entry["version"].as_str().unwrap().to_owned(),
                entry["verdict"].clone(),
            )
        })
        .collect()
}

// @verifies REQ-0147: the verdict of a release counts the Rule Sets required, met by exactly the release commit with the minimum version and waived as the point-in-time report states them at the end of the release day, over several days, with an unmet minimum version, a waiver and a stage that starts on the release day.
#[tokio::test]
async fn the_verdict_of_a_release_is_what_the_point_in_time_report_states() {
    let world = release_world().await;
    let read = world
        .releases(&format!("all=true&from={}&to={}", day(-15), day(0)))
        .await;
    let entries = read["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 6);
    for entry in entries {
        assert_eq!(
            entry["verdict"],
            point_in_time_verdict(&world, entry).await,
            "{entry}"
        );
    }
    let full = |required: i64, met: i64, waived: i64| json!({ "state": "full", "required": required, "met": met, "waived": waived });
    let a = "github.com/acme/a";
    let b = "github.com/acme/b";
    assert_eq!(
        verdicts(&read["entries"]),
        vec![
            (
                b.into(),
                "v3".into(),
                json!({ "state": "not_knowable", "required": null, "met": null, "waived": null })
            ),
            (a.into(), "v3".into(), full(2, 2, 0)),
            (
                a.into(),
                "v2".into(),
                json!({ "state": "not_full", "required": 2, "met": 1, "waived": 0 })
            ),
            (
                b.into(),
                "v2".into(),
                json!({ "state": "not_full", "required": 1, "met": 0, "waived": 0 })
            ),
            (b.into(), "v1".into(), full(1, 0, 1)),
            (a.into(), "v1".into(), full(2, 2, 0)),
        ],
        "a stage that starts later on the release day counts, an expired waiver does not"
    );
}

// @verifies REQ-0147, REQ-0185: the release detail always states the verdict, the latest releases and the history only on request, each the same as the read of the releases of a scope.
#[tokio::test]
async fn the_verdict_is_the_same_on_every_release_read() {
    let world = release_world().await;
    let read = world
        .releases(&format!("all=true&from={}&to={}", day(-15), day(0)))
        .await;
    for entry in read["entries"].as_array().unwrap() {
        let repository = entry["repository"].as_str().unwrap();
        let version = entry["version"].as_str().unwrap();
        let detail = world
            .read(format!(
                "/v1/releases/detail?repository={repository}&version={version}"
            ))
            .await;
        let mut counted = detail["verdict"].clone();
        counted.as_object_mut().unwrap().remove("sets");
        assert_eq!(counted, entry["verdict"], "{repository} {version}");
        let history = world
            .read(format!("/v1/releases?repository={repository}&verdict=true"))
            .await;
        let listed = history
            .as_array()
            .unwrap()
            .iter()
            .find(|release| release["version"] == entry["version"])
            .expect("the release in the history");
        assert_eq!(listed["verdict"], entry["verdict"]);
    }
    let latest = world.read("/v1/releases/latest?verdict=true".into()).await;
    for release in latest.as_array().unwrap() {
        let entry = read["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| {
                entry["repository"] == release["repository"]
                    && entry["version"] == release["version"]
            })
            .expect("the latest release in the read");
        assert_eq!(release["verdict"], entry["verdict"]);
    }
    let without = world.read("/v1/releases/latest".into()).await;
    assert!(
        without
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("verdict").is_none()),
        "{without}"
    );
    let history = world
        .read("/v1/releases?repository=github.com/acme/a".into())
        .await;
    assert!(
        history
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("verdict").is_none())
    );
    for query in ["verdict=false", "verdict=true&verdict=true", "verdict="] {
        let (status, _) = world
            .read_as(VIEWER, format!("/v1/releases/latest?{query}"))
            .await;
        assert_eq!(status, 400, "{query}");
    }
}

// @verifies REQ-0147, REQ-0171: a disabled member without a result keeps neither a release, a
// deployment of it nor a commit from being evidenced in full.
#[tokio::test]
async fn a_disabled_member_does_not_change_the_verdict() {
    let world = World::start().await;
    let a = "github.com/acme/a";
    world
        .sync("acme", &[("a", &[(VIEWER, "pull")], json!({}))])
        .await;
    world
        .register_policy(json!({
            "classes": { "all": { "type": "all" } },
            "assignments": [
                { "rule_set": set("gold"), "classes": ["all"],
                  "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" }] }
            ],
            "waivers": []
        }))
        .await;
    let rule = json!({
        "source": "github.com/standards/rules", "path": "checks", "id": "retired",
        "version": "1.0", "kind": "check"
    });
    let retired = RegisteredCheck::seed(&world.pool, rule, COMMIT).await;
    world
        .submit(
            "/v1/rule-set-registrations",
            json!({ "sender": "ci", "commit": COMMIT, "sets": [{
                "source": SETS, "path": "sets", "id": "gold", "version": "1.0",
                "definition": {}, "members": [world.check.member(true), retired.member(false)]
            }] }),
        )
        .await;
    world.recorded(a, at(-25, 0)).await;
    world.check(a, &sha('1'), &[("gold", "1.0")], true).await;
    world.release(a, "v1", &sha('1'), at(-5, 9)).await;
    world
        .deploy(a, "production", json!({ "version": "v1" }), at(-4, 9))
        .await;
    let full = json!({ "state": "full", "required": 1, "met": 1, "waived": 0 });

    let period = format!("all=true&from={}&to={}", day(-6), day(0));
    let releases = world.releases(&period).await;
    assert_eq!(releases["entries"][0]["verdict"], full, "{releases}");
    let deployments = world
        .read(format!("/v1/reports/deployments?{period}"))
        .await;
    assert_eq!(deployments["entries"][0]["verdict"], full, "{deployments}");
    let commit = world.commit_verdict(a, &sha('1')).await;
    assert_eq!(commit["state"], "full", "{commit}");
}

// @verifies REQ-0147: whether a Rule Set is met is judged against the Rule Sets registered when the read runs, and a repository with nothing required is evidenced in full.
#[tokio::test]
async fn the_verdict_judges_against_the_registrations_of_the_read() {
    let world = World::start().await;
    world
        .sync(
            "acme",
            &[("a", &[(VIEWER, "pull")], json!({ "tier": "gold" }))],
        )
        .await;
    world
        .sync("other", &[("free", &[(VIEWER, "pull")], json!({}))])
        .await;
    world
        .register_policy(json!({
            "classes": { "gold": { "type": "attribute", "name": "tier", "values": ["gold"] } },
            "assignments": [
                { "rule_set": set("gold"), "classes": ["gold"],
                  "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" }] }
            ],
            "waivers": []
        }))
        .await;
    let (a, free) = ("github.com/acme/a", "github.com/other/free");
    world.recorded(a, at(-25, 0)).await;
    world.recorded(free, at(-25, 0)).await;
    world.check(a, &sha('1'), &[("gold", "1.1")], true).await;
    world.check(free, &sha('2'), &[], true).await;
    world.release(a, "v1", &sha('1'), at(-5, 9)).await;
    world.release(free, "v1", &sha('2'), at(-5, 9)).await;
    let query = format!("all=true&from={}&to={}", day(-6), day(0));

    let before = world.releases(&query).await;
    assert_eq!(
        verdicts(&before["entries"]),
        vec![
            (
                free.into(),
                "v1".into(),
                json!({ "state": "full", "required": 0, "met": 0, "waived": 0 })
            ),
            (
                a.into(),
                "v1".into(),
                json!({ "state": "not_full", "required": 1, "met": 0, "waived": 0 })
            ),
        ]
    );
    world.register_sets(&[("gold", "1.1")]).await;
    let after = world.releases(&query).await;
    assert_eq!(
        after["entries"][1]["verdict"],
        json!({ "state": "full", "required": 1, "met": 1, "waived": 0 }),
        "a Rule Set registered after the release counts"
    );
}

// @verifies REQ-0148: the read lists the visible releases of the scope within the period, newest first, for every scope that names repositories, and rejects a policy or Rule Set scope.
#[tokio::test]
async fn the_releases_of_a_scope_are_listed_for_every_scope() {
    let world = release_world().await;
    let period = format!("from={}&to={}", day(-15), day(0));
    let listed = |read: Value| -> Vec<String> {
        read["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                format!(
                    "{}@{}",
                    entry["repository"].as_str().unwrap(),
                    entry["version"].as_str().unwrap()
                )
            })
            .collect()
    };
    let every = [
        "github.com/acme/b@v3",
        "github.com/acme/a@v3",
        "github.com/acme/a@v2",
        "github.com/acme/b@v2",
        "github.com/acme/b@v1",
        "github.com/acme/a@v1",
    ];
    let only_a = [
        "github.com/acme/a@v3",
        "github.com/acme/a@v2",
        "github.com/acme/a@v1",
    ];
    let class = "class_source=github.com/governance/policies&class_path=.&class_ref=refs/heads/main&class_id=gold";
    for (scope, expected) in [
        ("all=true", &every[..]),
        ("platform=github&host=github.com&owner=acme", &every[..]),
        ("mine=true", &only_a[..]),
        (class, &only_a[..]),
        ("property=tier&value=gold", &only_a[..]),
        ("repository=github.com/acme/a", &only_a[..]),
        ("repository=github.com/acme/hidden", &[][..]),
    ] {
        let read = world.releases(&format!("{scope}&{period}")).await;
        assert_eq!(read["total"], expected.len(), "{scope}");
        assert_eq!(listed(read), expected, "{scope}");
    }
    let narrow = world
        .releases(&format!("all=true&from={}&to={}", day(-4), day(-3)))
        .await;
    assert_eq!(
        listed(narrow),
        [
            "github.com/acme/a@v3",
            "github.com/acme/a@v2",
            "github.com/acme/b@v2"
        ]
    );
    let entry = &world
        .releases(&format!("repository=github.com/acme/a&{period}"))
        .await["entries"][0];
    assert_eq!(
        entry.as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "auth_method",
            "commit",
            "received_at",
            "repository",
            "sender",
            "verdict",
            "version"
        ]
    );
    for query in [
        format!("policy_source={POLICY}&policy_path=.&policy_ref={REF}&{period}"),
        format!("rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base&{period}"),
        "all=true".to_owned(),
        format!("all=true&from={}&to={}", day(-400), day(0)),
    ] {
        let (status, _) = world
            .read_as(VIEWER, format!("/v1/reports/releases?{query}"))
            .await;
        assert_eq!(status, 400, "{query}");
    }
}

// @verifies REQ-0148: the read lists at most 500 releases and states how many there are.
#[tokio::test]
async fn the_releases_of_a_scope_are_limited_with_the_total() {
    let world = World::start().await;
    let completed_at = sync_now();
    let viewer = access("all", completed_at, &[user(VIEWER, "pull", false)]);
    post_sync(
        world.address,
        "acme/*",
        completed_at,
        &[inventory_entry("a", false, &viewer)],
        &[],
    )
    .await;
    sqlx::query(
        "insert into release_facts (repository, version, commit_sha, sender, auth_method, received_at,
                                    repository_id)
         select 'github.com/acme/a', 'v' || n, $1, 'release-ci', 'api_key',
                $2 + n * interval '1 minute', identify_repository('github.com/acme/a')
         from generate_series(1, 501) as n",
    )
    .bind(sha('1'))
    .bind(at(-2, 0))
    .execute(&world.pool)
    .await
    .expect("record the releases");
    let read = world
        .releases(&format!(
            "repository=github.com/acme/a&from={}&to={}",
            day(-2),
            day(0)
        ))
        .await;
    assert_eq!(read["total"], 501);
    let entries = read["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 500);
    assert_eq!(entries[0]["version"], "v501");
    assert_eq!(entries[499]["version"], "v2");
    assert_eq!(
        entries[0]["verdict"],
        json!({ "state": "not_knowable", "required": null, "met": null, "waived": null }),
        "a repository without recorded state and check attestation"
    );
}

// @verifies REQ-0147, REQ-0185: the release detail lists the required Rule Sets behind the verdict, each with its minimum version, policy, waiver, whether it is met and what the release commit bound of it, for an unmet minimum version, a Rule Set not bound, an incomplete one, a waived one and a met one; the counts equal the list, and every listed Rule Set is one the point-in-time report requires that day.
#[tokio::test]
async fn the_release_detail_lists_the_required_rule_sets_behind_the_verdict() {
    let world = release_world().await;
    let a = "github.com/acme/a";
    world.check(a, &sha('6'), &[("base", "2.0")], true).await;
    world.release(a, "v4", &sha('6'), at(-1, 9)).await;
    let read = world
        .releases(&format!("all=true&from={}&to={}", day(-15), day(0)))
        .await;
    let mut details = std::collections::HashMap::new();
    for entry in read["entries"].as_array().unwrap() {
        let repository = entry["repository"].as_str().unwrap();
        let version = entry["version"].as_str().unwrap();
        let detail = world
            .read(format!(
                "/v1/releases/detail?repository={repository}&version={version}"
            ))
            .await;
        let verdict = &detail["verdict"];
        if verdict["state"] == "not_knowable" {
            assert!(verdict["sets"].is_null(), "{verdict}");
            continue;
        }
        let sets = verdict["sets"].as_array().unwrap();
        let count = |test: &dyn Fn(&Value) -> bool| sets.iter().filter(|s| test(s)).count();
        assert_eq!(verdict["required"], sets.len());
        assert_eq!(verdict["waived"], count(&|s| !s["waiver"].is_null()));
        assert_eq!(verdict["met"], count(&|s| s["met"] == true));
        let day = &entry["received_at"].as_str().unwrap()[..10];
        let report = world
            .read(format!(
                "/v1/reports/point-in-time?repository={repository}&date={day}"
            ))
            .await;
        for set in sets {
            let required = report["sets"].as_array().unwrap().iter().any(|r| {
                r["set"] == set["set"]
                    && r["minimum_version"] == set["minimum_version"]
                    && r["policy"] == set["policy"]
                    && r["waiver"] == set["waiver"]
            });
            assert!(required, "{set} is required on {day}: {report}");
        }
        details.insert(
            format!("{repository}@{version}"),
            without_state(verdict["sets"].clone()),
        );
    }
    let policy = json!({ "source": POLICY, "path": ".", "ref": REF, "version": "1.0" });
    let entry = |id: &str, minimum: &str, waiver: Value, met: bool, bound: Value| {
        json!({ "set": set(id), "minimum_version": minimum, "policy": policy,
                "waiver": waiver, "met": met, "bound": bound })
    };
    let bound = |version: &str, complete: bool| json!({ "version": version, "complete": complete });
    assert_eq!(
        details["github.com/acme/a@v2"],
        json!([
            entry("base", "2.0", Value::Null, false, bound("1.0", true)),
            entry("gold", "1.0", Value::Null, true, bound("1.0", true))
        ]),
        "an unmet minimum version"
    );
    assert_eq!(
        details["github.com/acme/a@v4"],
        json!([
            entry("base", "2.0", Value::Null, true, bound("2.0", true)),
            entry("gold", "1.0", Value::Null, false, Value::Null)
        ]),
        "a Rule Set that the commit does not bind"
    );
    assert_eq!(
        details["github.com/acme/b@v1"],
        json!([entry(
            "base",
            "1.0",
            json!({ "reason": "Replaced next quarter.", "expires": day(-5).to_string() }),
            false,
            bound("1.0", false)
        )]),
        "a waived Rule Set"
    );
    let mut failing = entry("base", "1.0", Value::Null, false, bound("1.0", false));
    let member = world.check.member(true);
    failing["non_passing_members"] = json!([{
        "source": member["source"], "path": member["path"], "id": member["id"],
        "version": member["version"], "status": "FAIL"
    }]);
    assert_eq!(
        details["github.com/acme/b@v2"],
        json!([failing]),
        "an incomplete Rule Set names its members that do not pass"
    );
}

impl World {
    async fn commit_verdict(&self, repository: &str, commit: &str) -> Value {
        self.read(format!(
            "/v1/repositories/commit-verdict?repository={repository}&commit={commit}"
        ))
        .await
    }

    /// The commit verdict, after a release of the commit today got the same one, without the
    /// day and the next change, which the release detail does not state.
    async fn verdict_of_both(&self, repository: &str, commit: &str) -> Value {
        let version = format!("v-{commit}");
        self.release(repository, &version, commit, sync_now()).await;
        let detail = self
            .read(format!(
                "/v1/releases/detail?repository={repository}&version={version}"
            ))
            .await;
        let read = self.commit_verdict(repository, commit).await;
        let mut comparable = read.clone();
        for field in ["day", "next"] {
            comparable
                .as_object_mut()
                .expect("a verdict")
                .remove(field)
                .expect(field);
        }
        assert_eq!(comparable, detail["verdict"], "{repository} {commit}");
        assert_eq!(read["day"], day(0).to_string());
        read
    }
}

/// The ID of each set and, when it is failing, the statuses of its members that do not pass.
fn judged(verdict: &Value) -> Vec<(String, bool, Option<Vec<String>>)> {
    verdict["sets"]
        .as_array()
        .expect("sets")
        .iter()
        .map(|entry| {
            let members = entry.get("non_passing_members").map(|members| {
                members
                    .as_array()
                    .expect("members")
                    .iter()
                    .map(|member| member["status"].as_str().expect("a status").to_owned())
                    .collect()
            });
            (
                entry["set"]["id"].as_str().expect("an ID").to_owned(),
                entry["met"].as_bool().expect("met"),
                members,
            )
        })
        .collect()
}

/// The repositories acme/a, which the gold policy selects, and acme/b with a waiver in force, and
/// other/c, of whose owner nothing is required.
async fn commit_world() -> World {
    let world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[(VIEWER, "push")], json!({ "tier": "gold" })),
                ("b", &[(VIEWER, "pull")], json!({})),
            ],
        )
        .await;
    world
        .sync("other", &[("c", &[(VIEWER, "pull")], json!({}))])
        .await;
    world
        .register_sets(&[("base", "1.0"), ("base", "2.0"), ("gold", "1.0")])
        .await;
    world
        .register_policy(json!({
            "classes": {
                "everyone": { "type": "all" },
                "gold": { "type": "attribute", "name": "tier", "values": ["gold"] }
            },
            "assignments": [
                { "rule_set": set("base"), "classes": ["everyone"],
                  "stages": [{ "date": day(-30).to_string(), "minimum_version": "2.0" }] },
                { "rule_set": set("gold"), "classes": ["gold"],
                  "stages": [{ "date": day(-30).to_string(), "minimum_version": "1.0" }] }
            ],
            "waivers": [{
                "repository": "github.com/acme/b", "rule_set": set("base"),
                "reason": "Replaced next quarter.", "expires": day(5).to_string()
            }]
        }))
        .await;
    for repository in ["acme/a", "acme/b", "other/c"] {
        world
            .recorded(&format!("github.com/{repository}"), at(-25, 0))
            .await;
    }
    world
}

const A: &str = "github.com/acme/a";

/// A check attestation: its repository, commit, bound sets and whether the check passed.
type Check = (
    &'static str,
    char,
    &'static [(&'static str, &'static str)],
    bool,
);

// @verifies REQ-0171, REQ-0147: a commit gets the verdict that a release of it gets the same day, full, not
// full with a missing, an outdated and a failing set, which names its members, with a waiver and
// with nothing required.
#[tokio::test]
async fn a_commit_gets_the_verdict_of_a_release_of_it_today() {
    let world = commit_world().await;
    let checks: [Check; 6] = [
        (A, '2', &[("base", "2.0"), ("gold", "1.0")], true),
        (A, '6', &[("base", "2.0")], true),
        (A, '1', &[("base", "1.0"), ("gold", "1.0")], true),
        (A, '7', &[("base", "2.0"), ("gold", "3.0")], false),
        ("github.com/acme/b", '3', &[], true),
        ("github.com/other/c", '4', &[], true),
    ];
    for (repository, commit, sets, passing) in checks {
        world.check(repository, &sha(commit), sets, passing).await;
    }

    let full = world.verdict_of_both(A, &sha('2')).await;
    assert_eq!(full["state"], "full");
    assert_eq!(
        judged(&full),
        [("base".into(), true, None), ("gold".into(), true, None)]
    );
    let missing = world.verdict_of_both(A, &sha('6')).await;
    assert_eq!(missing["state"], "not_full");
    assert_eq!(
        judged(&missing),
        [("base".into(), true, None), ("gold".into(), false, None)]
    );
    let outdated = world.verdict_of_both(A, &sha('1')).await;
    assert_eq!(outdated["state"], "not_full");
    assert_eq!(
        judged(&outdated),
        [("base".into(), false, None), ("gold".into(), true, None)]
    );
    let failing = world.verdict_of_both(A, &sha('7')).await;
    assert_eq!(failing["state"], "not_full");
    assert_eq!(
        judged(&failing),
        [
            ("base".into(), false, Some(vec!["FAIL".into()])),
            ("gold".into(), false, Some(vec![])),
        ],
        "an unregistered version is failing without members"
    );
    let waived = world.verdict_of_both("github.com/acme/b", &sha('3')).await;
    assert_eq!(
        (&waived["state"], &waived["waived"]),
        (&json!("full"), &json!(1))
    );
    let nothing = world.verdict_of_both("github.com/other/c", &sha('4')).await;
    assert_eq!(
        (&nothing["state"], &nothing["required"], &nothing["sets"]),
        (&json!("full"), &json!(0), &json!([]))
    );
}

// @verifies REQ-0171: a commit without a check attestation is not knowable, also with hook runs
// or a newer check of another commit, and so is a repository the viewer cannot see or that is
// unknown.
#[tokio::test]
async fn a_commit_without_a_visible_check_is_not_knowable() {
    let world = commit_world().await;
    world
        .submit(
            "/v1/attestations",
            attestation_envelope(
                A,
                &["pre-commit"],
                &sha('8'),
                std::slice::from_ref(&world.check),
                &["PASS"],
            ),
        )
        .await;
    world
        .check(A, &sha('2'), &[("base", "2.0"), ("gold", "1.0")], true)
        .await;

    let nothing = json!({
        "day": day(0).to_string(), "state": "not_knowable", "required": null, "met": null,
        "waived": null, "sets": null, "next": null
    });
    for (repository, commit) in [(A, '9'), (A, '8'), ("github.com/acme/unknown", '2')] {
        assert_eq!(
            world.commit_verdict(repository, &sha(commit)).await,
            nothing,
            "{repository} {commit}"
        );
    }
    let path =
        |commit: &str| format!("/v1/repositories/commit-verdict?repository={A}&commit={commit}");
    assert_eq!(
        world.read_as(STRANGER, path(&sha('2'))).await,
        (200, nothing)
    );
    assert_eq!(world.read(path(&sha('2'))).await["state"], "full");
    assert_eq!(world.read_as(VIEWER, path("abc")).await.0, 400);
}

/// The repository acme/a with a passing check of commit 2 that binds base 2.0 and gold 1.0, under a
/// policy with later stages: base 3.0 and the first of gold in ten days, base 4.0 in twenty. The
/// waiver of base ends in four days when `waived`.
async fn staged_world(waived: bool) -> World {
    let world = World::start().await;
    world
        .sync(
            "acme",
            &[
                ("a", &[(VIEWER, "pull")], json!({})),
                ("hidden", &[(STRANGER, "pull")], json!({})),
            ],
        )
        .await;
    world
        .register_sets(&[("base", "2.0"), ("gold", "1.0")])
        .await;
    let waivers = if waived {
        json!([{
            "repository": A, "rule_set": set("base"),
            "reason": "Replaced soon.", "expires": day(4).to_string()
        }])
    } else {
        json!([])
    };
    world
        .register_policy(json!({
            "classes": { "everyone": { "type": "all" } },
            "assignments": [
                { "rule_set": set("base"), "classes": ["everyone"],
                  "stages": [{ "date": day(-30).to_string(), "minimum_version": "2.0" },
                             { "date": day(10).to_string(), "minimum_version": "3.0" },
                             { "date": day(20).to_string(), "minimum_version": "4.0" }] },
                { "rule_set": set("gold"), "classes": ["everyone"],
                  "stages": [{ "date": day(10).to_string(), "minimum_version": "1.0" }] }
            ],
            "waivers": waivers
        }))
        .await;
    for repository in [A, "github.com/acme/hidden"] {
        world.recorded(repository, at(-25, 0)).await;
        world
            .check(
                repository,
                &sha('2'),
                &[("base", "2.0"), ("gold", "1.0")],
                true,
            )
            .await;
    }
    world
}

// @verifies REQ-0171: a commit verdict names the next day on which the requirements change with
// each change of it and the state the commit would have then, and none without a later change or
// for a commit nothing is known about.
#[tokio::test]
async fn a_commit_verdict_names_the_next_change() {
    let staged = staged_world(false).await;
    let verdict = staged.commit_verdict(A, &sha('2')).await;
    assert_eq!(verdict["state"], "full");
    let change = |kind: &str, id: &str, minimum: &str| json!({ "kind": kind, "set": set(id), "minimum_version": minimum });
    assert_eq!(
        verdict["next"],
        json!({
            "date": day(10).to_string(), "state": "not_full",
            "changes": [change("stage", "base", "3.0"), change("stage", "gold", "1.0")]
        })
    );
    assert_eq!(
        staged.commit_verdict(A, &sha('9')).await["next"],
        Value::Null
    );
    let (_, foreign) = staged
        .read_as(
            STRANGER,
            format!(
                "/v1/repositories/commit-verdict?repository={A}&commit={}",
                sha('2')
            ),
        )
        .await;
    assert_eq!(foreign["next"], Value::Null, "the viewer cannot see it");

    let waived = staged_world(true).await;
    assert_eq!(
        waived.commit_verdict(A, &sha('2')).await["next"],
        json!({
            "date": day(4).to_string(), "state": "full",
            "changes": [change("waiver_end", "base", "2.0")]
        })
    );
    let settled = commit_world().await;
    settled
        .check(A, &sha('2'), &[("base", "2.0"), ("gold", "1.0")], true)
        .await;
    assert_eq!(
        settled.commit_verdict(A, &sha('2')).await["next"],
        Value::Null
    );
}

// @verifies REQ-0180, REQ-0080: the overview states the verdict of the observed head of each
// visible repository only on request, the one the commit verdict states without its sets.
#[tokio::test]
async fn the_overview_states_the_verdict_of_the_head_on_request() {
    let world = staged_world(false).await;
    sqlx::query(
        "insert into repository_current_heads
             (repository_id, branch, commit_sha, committed_at, observed_at)
         select repository_id, 'main', $1, now(), now() from repository_inventory",
    )
    .bind(sha('2'))
    .execute(&world.pool)
    .await
    .expect("observe the heads");
    let overview = world
        .read("/v1/repositories/overview?verdict=true".into())
        .await;
    let entries = overview["repositories"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "the hidden repository is not listed");
    let mut verdict = world.commit_verdict(A, &sha('2')).await;
    for field in ["day", "next", "sets"] {
        verdict
            .as_object_mut()
            .expect("a verdict")
            .remove(field)
            .expect(field);
    }
    assert_eq!(verdict["state"], "full");
    assert_eq!(entries[0]["head"]["verdict"], verdict);
    let without = world.read("/v1/repositories/overview".into()).await;
    let head = &without["repositories"][0]["head"];
    assert!(head.is_object() && head.get("verdict").is_none(), "{head}");
    for query in ["verdict=false", "verdict=", "verdict=true&verdict=true"] {
        let path = format!("/v1/repositories/overview?{query}");
        assert_eq!(world.read_as(VIEWER, path).await.0, 400, "{query}");
    }
}

/// The target, version or commit and state of the verdict of each entry.
fn deployed(entries: &Value) -> Vec<(&str, &str, &str)> {
    entries
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["target"]["name"].as_str().expect("a target"),
                entry["version"]
                    .as_str()
                    .or(entry["reported_commit"].as_str())
                    .expect("a reference"),
                entry["verdict"]["state"].as_str().expect("a state"),
            )
        })
        .collect()
}

/// The deployments of `release_world`: a v1 before and after base 2.0 is required, then commit 2,
/// a version of b without a release, and one of the hidden repository.
async fn deployed_world() -> World {
    let world = release_world().await;
    let (a, b) = (A, "github.com/acme/b");
    let version = |version: &str| json!({ "version": version });
    world.deploy(a, "stage", version("v1"), at(-10, 9)).await;
    world.deploy(a, "live", version("v1"), at(-2, 8)).await;
    world
        .deploy(a, "live", json!({ "commit": sha('2') }), at(-2, 9))
        .await;
    world.deploy(b, "live", version("none"), at(-1, 9)).await;
    world
        .deploy("github.com/acme/hidden", "live", version("v1"), at(-1, 10))
        .await;
    world
}

// @verifies REQ-0177, REQ-0080: the current deployments state on request the verdict of the
// deployed commit on the day of the deployment, not knowable for an unrecorded release.
#[tokio::test]
async fn the_current_deployments_state_the_verdict_on_request() {
    let world = deployed_world().await;
    let commit = sha('2');
    let read = world.read("/v1/deployments?verdict=true".into()).await;
    assert_eq!(
        deployed(&read),
        [
            ("live", "none", "not_knowable"),
            ("live", commit.as_str(), "full"),
            ("stage", "v1", "full"),
        ]
    );
    assert_eq!(
        read[1]["verdict"],
        json!({ "state": "full", "required": 2, "met": 2, "waived": 0 })
    );
    let without = world.read("/v1/deployments".into()).await;
    assert!(
        without
            .as_array()
            .expect("entries")
            .iter()
            .all(|entry| entry.get("verdict").is_none())
    );
    let (status, _) = world
        .read_as(VIEWER, "/v1/deployments?verdict=false".into())
        .await;
    assert_eq!(status, 400);
}

// @verifies REQ-0178, REQ-0177, REQ-0080: the report lists the deployments of the visible
// repositories of the scope in the period, newest first, those replaced since marked, each with
// the verdict of its day.
#[tokio::test]
async fn the_deployments_of_a_scope_are_listed_with_those_replaced_since() {
    let world = deployed_world().await;
    let commit = sha('2');
    let period = format!("from={}&to={}", day(-15), day(0));
    let read = |query: String| world.read(format!("/v1/reports/deployments?{query}"));
    let all = read(format!("all=true&{period}")).await;
    assert_eq!(all["total"], 4);
    assert_eq!(
        deployed(&all["entries"]),
        [
            ("live", "none", "not_knowable"),
            ("live", commit.as_str(), "full"),
            ("live", "v1", "not_full"),
            ("stage", "v1", "full"),
        ],
        "the same commit is judged by the requirements of the day of each deployment"
    );
    let entries = all["entries"].as_array().expect("entries");
    let current: Vec<&Value> = entries.iter().map(|entry| &entry["current"]).collect();
    assert_eq!(current, [true, true, false, true]);
    let commits: Vec<&Value> = entries.iter().map(|entry| &entry["commit"]).collect();
    assert_eq!(
        commits,
        [
            &Value::Null,
            &json!(sha('2')),
            &json!(sha('1')),
            &json!(sha('1'))
        ]
    );
    let narrow = read(format!("repository={A}&from={}&to={}", day(-10), day(-10))).await;
    assert_eq!(deployed(&narrow["entries"]), [("stage", "v1", "full")]);
    assert_eq!(
        read(format!("mine=true&{period}")).await["total"],
        3,
        "only acme/a can be pushed to"
    );
    let hidden = read(format!("repository=github.com/acme/hidden&{period}")).await;
    assert_eq!(hidden, json!({ "total": 0, "entries": [] }));
    for query in [
        format!("policy_source={POLICY}&policy_path=.&policy_ref={REF}&{period}"),
        format!("rule_set_source={SETS}&rule_set_path=sets&rule_set_id=base&{period}"),
        "all=true".to_owned(),
        format!("all=true&verdict=true&{period}"),
    ] {
        let path = format!("/v1/reports/deployments?{query}");
        assert_eq!(world.read_as(VIEWER, path).await.0, 400, "{query}");
    }
}

// @verifies REQ-0178: the report lists at most 500 deployments and states how many there are.
#[tokio::test]
async fn the_deployments_of_a_scope_are_limited_with_the_total() {
    let world = release_world().await;
    world
        .deploy(A, "live", json!({ "version": "v1" }), at(-2, 0))
        .await;
    sqlx::query(
        "insert into deployment_events
             (sender, target_name, repository, version, auth_method, received_at, repository_id)
         select 'ops', 'live', $1, 'w' || n, 'api_key', $2 + n * interval '1 minute',
                identify_repository($1)
         from generate_series(1, 500) as n",
    )
    .bind(A)
    .bind(at(-2, 0))
    .execute(&world.pool)
    .await
    .expect("record the deployments");
    let read = world
        .read(format!(
            "/v1/reports/deployments?all=true&from={}&to={}",
            day(-2),
            day(0)
        ))
        .await;
    assert_eq!(read["total"], 501);
    let entries = read["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 500);
    assert_eq!(entries[0]["version"], "w500");
    assert_eq!(entries[499]["version"], "w1");
}
