mod support {
    pub mod http_get_as;
    pub mod http_response;
    pub mod kept_requirements;
    pub mod migrated;
    pub mod normalized_policies;
    pub mod policy_states;
    pub mod postgres;
}

use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use ledger::config::OverviewConfig;
use ledger::{backfill, http};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use support::http_get_as::get_as;
use support::kept_requirements::keep_policy_requirements;
use support::migrated::{migrated_pool, migrated_postgres};
use support::normalized_policies::normalize_policy_states;
use support::policy_states::without_state;
use tokio::net::TcpListener;

const POLICY: &str = "github.com/governance/policies";
const REF: &str = "refs/heads/main";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const SETS: &str = "github.com/standards/sets";

fn day(offset: i64) -> String {
    (Utc::now().date_naive() + TimeDelta::days(offset)).to_string()
}

fn read_validator(name: &str) -> jsonschema::Validator {
    let contracts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("why/contracts");
    let load = |path: std::path::PathBuf| -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("a schema")).expect("JSON")
    };
    let mut registry = jsonschema::Registry::new();
    for api in ["read", "ingest"] {
        for file in std::fs::read_dir(contracts.join(api)).expect("the contracts") {
            let path = file.expect("an entry").path();
            let file = path
                .file_name()
                .and_then(|file| file.to_str())
                .expect("a name");
            if file.ends_with(".schema.json") {
                registry = registry
                    .add(
                        format!("https://schemas.test/{api}/{file}"),
                        load(path.clone()),
                    )
                    .expect("a resource");
            }
        }
    }
    let registry = registry.prepare().expect("the registry");
    jsonschema::options()
        .with_base_uri(format!("https://schemas.test/read/{name}.schema.json"))
        .with_registry(&registry)
        .should_validate_formats(true)
        .build(&load(contracts.join(format!("read/{name}.schema.json"))))
        .expect("a valid schema")
}

struct World {
    pool: PgPool,
    address: SocketAddr,
    next: u32,
}

impl World {
    async fn start() -> (Self, support::migrated::TestDatabase) {
        let database = migrated_postgres().await;
        let pool = migrated_pool(&database).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        (
            Self {
                pool,
                address,
                next: 1,
            },
            database,
        )
    }

    /// A repository of `owner` that viewer 1 may see, with its property values.
    async fn repository(&self, owner: &str, name: &str, archived: bool, fork: bool) {
        sqlx::query(
            "with identified as (
                 select identify_repository('github.com/' || $1 || '/' || $2) as id
             ), inventory as (
                 insert into repository_inventory
                     (repository_id, platform, host, owner, name, sender, default_branch, archived, fork,
                      first_seen_at, last_seen_at)
                 select id, 'github', 'github.com', $1, $2, 'test', 'main', $3, $4, now(), now()
                 from identified
             ), access as (
                 insert into repository_access (repository_id, coverage, read_at)
                 select id, 'all', now() from identified
             )
             insert into repository_access_users
                 (repository_id, user_id, permission, administrator)
             select id, 1, 'pull', false from identified",
        )
        .bind(owner)
        .bind(name)
        .bind(archived)
        .bind(fork)
        .execute(&self.pool)
        .await
        .expect("store the repository");
    }

    async fn properties(&self, owner: &str, name: &str, properties: Value, coverage: &str) {
        sqlx::query(
            "insert into repository_properties
                 (repository_id, properties, since, coverage)
             values (identify_repository('github.com/' || $1 || '/' || $2), $3, now(), $4)",
        )
        .bind(owner)
        .bind(name)
        .bind(properties)
        .bind(coverage)
        .execute(&self.pool)
        .await
        .expect("store the properties");
    }

    /// The newest check attestation of the repository with the sets it binds as
    /// `(id, version, registered, complete)`.
    async fn check(&mut self, repository: &str, bound: &[(&str, &str, bool, bool)]) {
        let id = format!("0192f0a0-0000-7000-8000-{:012}", self.next);
        self.next += 1;
        sqlx::query(
            "with stored as (
                 insert into attestations
                     (id, sender, repository, commit_sha, execution_points, overall, schema_version, document,
                      repository_id)
                 values ($1::uuid, 'ci', $2, $3, array['check'], 'PASS', 1, '{}',
                         identify_repository($2))
             )
             insert into repository_current_attestations
                 (repository_id, execution_points, attestation_id, sender, commit_sha, overall, received_at)
             values (identify_repository($2), array['check'], $1::uuid, 'ci', $3, 'PASS', now())",
        )
        .bind(&id)
        .bind(repository)
        .bind(COMMIT)
        .execute(&self.pool)
        .await
        .expect("store the check attestation");
        for (set, version, registered, complete) in bound {
            let members = if *complete || !registered {
                json!([])
            } else {
                json!([{ "source": SETS, "path": "checks", "id": "lint", "version": "1.0", "status": "FAIL" }])
            };
            sqlx::query(
                "insert into repository_current_rule_set_completeness
                     (repository_id, rule_set_source, rule_set_path, rule_set_id, version, attestation_id,
                      registered, complete, non_passing_members)
                 values (identify_repository($1), $2, 'sets', $3, $4, $5::uuid, $6, $7, $8)",
            )
            .bind(repository)
            .bind(SETS)
            .bind(set)
            .bind(version)
            .bind(&id)
            .bind(registered)
            .bind(complete)
            .bind(members)
            .execute(&self.pool)
            .await
            .expect("store the completeness");
        }
    }

    /// Registers a policy version and binds the policy to the owner.
    async fn policy(&self, source: &str, version: &str, assignments: Value, classes: Value) {
        self.waiving_policy(source, version, assignments, classes, json!([]))
            .await;
    }

    /// Registers a policy version with waivers.
    async fn waiving_policy(
        &self,
        source: &str,
        version: &str,
        assignments: Value,
        classes: Value,
        waivers: Value,
    ) {
        sqlx::query(
            "insert into policy_states
                 (source, path, ref, version, commit_sha, document, digest, sender, became_current,
                  repository_id)
             values ($1, '.', $2, $3, $4, $5, 'v2:sha256:' || md5($1 || $3), 'cockpit', true,
                     identify_repository($1))",
        )
        .bind(source)
        .bind(REF)
        .bind(version)
        .bind(COMMIT)
        .bind(json!({
            "kind": "please-behave/policy", "format": 2, "version": version,
            "classes": classes, "assignments": assignments, "waivers": waivers
        }))
        .execute(&self.pool)
        .await
        .expect("register the policy");
        normalize_policy_states(&self.pool)
            .await
            .expect("normalize");
    }

    async fn bind(&self, owner: &str, source: &str, event: &str) {
        sqlx::query(
            "insert into policy_binding_events
                 (platform, host, owner, source, path, ref, event, actor_id, actor_name,
                  repository_id)
             values ('github', 'github.com', $1, $2, '.', $3, $4, 5, 'Ada',
                     identify_repository($2))",
        )
        .bind(owner)
        .bind(source)
        .bind(REF)
        .bind(event)
        .execute(&self.pool)
        .await
        .expect("bind the policy");
    }

    async fn read(&self, path: String, viewer: &'static str) -> Value {
        let address = self.address;
        let body_path = path.clone();
        let (status, body) =
            tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", viewer)]))
                .await
                .expect("the read finishes");
        assert_eq!(status, 200, "{body}");
        let body: Value = serde_json::from_str(&body).expect("a JSON body");
        let schema = match path_of(&body_path) {
            "/v1/repositories/policy" => "repository-policy",
            "/v1/repositories/overview" => "repository-overview",
            "/v1/policy-bindings/summary" => "policy-summary",
            other => panic!("no schema for {other}"),
        };
        let validator = read_validator(schema);
        assert!(validator.is_valid(&body), "{body}");
        body
    }

    /// The `policy` summary of every entry of the overview without its `unmet_since`, after the
    /// kept requirements and the timeline are recomputed from the seeded state.
    async fn summaries(&self, viewer: &'static str) -> Vec<(String, Value)> {
        self.policy_fields("policy", viewer)
            .await
            .into_iter()
            .map(|(repository, policy)| (repository, undated(policy)))
            .collect()
    }

    /// One policy field of every entry of the overview, after the kept requirements and the
    /// timeline are recomputed from the seeded state.
    async fn policy_fields(&self, field: &str, viewer: &'static str) -> Vec<(String, Value)> {
        keep_policy_requirements(&self.pool)
            .await
            .expect("keep the requirements");
        let body = self
            .read("/v1/repositories/overview".to_owned(), viewer)
            .await;
        body["repositories"]
            .as_array()
            .expect("repositories")
            .iter()
            .map(|entry| {
                (
                    entry["repository"].as_str().expect("repository").to_owned(),
                    entry[field].clone(),
                )
            })
            .collect()
    }

    async fn latest_check(&self, repository: &str, viewer: &'static str) -> Value {
        self.read(
            format!("/v1/repositories/policy?repository=github.com%2F{repository}"),
            viewer,
        )
        .await["latest_check"]
            .clone()
    }

    /// The latest check of the overview without its failed rules, which the policy read does not
    /// name.
    async fn overview_check(&self, repository: &str, viewer: &'static str) -> Value {
        let mut check = self
            .policy_fields("latest_check", viewer)
            .await
            .into_iter()
            .find(|(name, _)| name == &format!("github.com/{repository}"))
            .expect("the repository is in the overview")
            .1;
        if let Some(fields) = check.as_object_mut() {
            fields.remove("failed_rules").expect("the failed rules");
        }
        check
    }

    async fn detail(&self, repository: &str, viewer: &'static str) -> Vec<Value> {
        let body = self
            .read(
                format!("/v1/repositories/policy?repository=github.com%2F{repository}"),
                viewer,
            )
            .await;
        body["sets"].as_array().expect("sets").clone()
    }
}

/// A `policy` summary without its `unmet_since`, which carries the time the test recorded the
/// outcomes and is verified on its own.
fn undated(mut policy: Value) -> Value {
    if let Some(summary) = policy.as_object_mut() {
        assert!(summary.remove("unmet_since").is_some(), "{policy}");
    }
    policy
}

fn path_of(uri: &str) -> &str {
    uri.split_once('?').map_or(uri, |(path, _)| path)
}

fn rule_set(id: &str) -> Value {
    json!({ "source": SETS, "path": "sets", "id": id })
}

fn assignment(set: &str, classes: &[&str], stages: &[(String, &str)]) -> Value {
    json!({
        "rule_set": rule_set(set), "classes": classes,
        "stages": stages
            .iter()
            .map(|(date, minimum)| json!({ "date": date, "minimum_version": minimum }))
            .collect::<Vec<_>>()
    })
}

fn everyone() -> Value {
    json!({ "everyone": { "type": "all" } })
}

// @verifies REQ-0108, REQ-0109, REQ-0163: every outcome is evaluated against the newest check attestation and an announced stage reports its readiness.
#[tokio::test]
async fn every_outcome_and_readiness_is_evaluated_against_the_newest_check_attestation() {
    let (mut world, _database) = World::start().await;
    for name in [
        "evidence",
        "missing",
        "outdated",
        "failing",
        "unregistered",
        "met",
        "ready",
    ] {
        world.repository("acme", name, false, false).await;
    }
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment(
                "base",
                &["everyone"],
                &[(day(-30), "1.0"), (day(-1), "2.0"), (day(30), "3.0")]
            )]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.check("github.com/acme/missing", &[]).await;
    world
        .check("github.com/acme/outdated", &[("base", "1.5", true, true)])
        .await;
    world
        .check("github.com/acme/failing", &[("base", "2.0", true, false)])
        .await;
    world
        .check(
            "github.com/acme/unregistered",
            &[("base", "2.1", false, false)],
        )
        .await;
    world
        .check("github.com/acme/met", &[("base", "2.0.0", true, true)])
        .await;
    world
        .check("github.com/acme/ready", &[("base", "3.1", true, true)])
        .await;

    for (name, outcome) in [
        ("evidence", "no_evidence"),
        ("failing", "failing"),
        ("met", "met"),
        ("missing", "missing"),
        ("outdated", "outdated"),
        ("ready", "met"),
        ("unregistered", "failing"),
    ] {
        let sets = world.detail(&format!("acme/{name}"), "1").await;
        assert_eq!(sets.len(), 1, "{name}");
        assert_eq!(sets[0]["set"], rule_set("base"), "{name}");
        assert_eq!(sets[0]["outcome"], outcome, "{name}");
    }

    let failing = &world.detail("acme/failing", "1").await[0];
    assert_eq!(failing["outcome"], "failing");
    assert_eq!(failing["bound_version"], "2.0");
    assert_eq!(failing["non_passing_members"][0]["status"], "FAIL");
    assert_eq!(
        without_state(failing.clone())["minimum"],
        json!({
            "version": "2.0", "date": day(-1),
            "policy": { "source": POLICY, "path": ".", "ref": REF, "version": "1.0" },
            "assignment": 0
        })
    );
    assert_eq!(
        failing["announced"],
        json!([{ "date": day(30), "minimum_version": "3.0", "ready": false }])
    );
    let met = &world.detail("acme/met", "1").await[0];
    assert_eq!(met["outcome"], "met");
    assert_eq!(met["announced"][0]["ready"], false);
    let ready = &world.detail("acme/ready", "1").await[0];
    assert_eq!(ready["announced"][0]["ready"], true);
    let evidence = &world.detail("acme/evidence", "1").await[0];
    assert_eq!(evidence["outcome"], "no_evidence");
    assert_eq!(evidence["bound_version"], Value::Null);
    assert_eq!(evidence["announced"][0]["ready"], false);
    assert_eq!(
        world.detail("acme/outdated", "1").await[0]["bound_version"],
        "1.5"
    );
}

// @verifies REQ-0108, REQ-0163: a stage turns from announced to in force on its date.
#[tokio::test]
async fn a_stage_is_in_force_from_its_date_and_announced_before() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world.check("github.com/acme/app", &[]).await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(1), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;

    let announced = &world.detail("acme/app", "1").await[0];
    assert_eq!(announced["outcome"], Value::Null);
    assert_eq!(announced["minimum"], Value::Null);
    assert_eq!(
        announced["announced"],
        json!([{ "date": day(1), "minimum_version": "1.0", "ready": false }])
    );

    sqlx::query("update policy_state_assignment_stages set stage_date = $1::date")
        .bind(day(0))
        .execute(&world.pool)
        .await
        .expect("let the date arrive");
    let in_force = &world.detail("acme/app", "1").await[0];
    assert_eq!(in_force["outcome"], "missing");
    assert_eq!(in_force["minimum"]["date"], day(0));
    assert_eq!(in_force["announced"], json!([]));
}

// @verifies REQ-0161: property, list and all classes select repositories, and forks, archived repositories and unknown properties select nothing unless listed.
#[tokio::test]
async fn classes_select_repositories_by_property_list_and_all() {
    let (world, _database) = World::start().await;
    for (name, archived, fork, properties, coverage) in [
        (
            "critical",
            false,
            false,
            json!({ "tier": "critical", "team": ["a", "b"] }),
            "known",
        ),
        (
            "plain",
            false,
            false,
            json!({ "tier": "low", "flag": "true" }),
            "known",
        ),
        ("unknown", false, false, json!({}), "unknown"),
        (
            "forked",
            false,
            true,
            json!({ "tier": "critical" }),
            "known",
        ),
        (
            "archived",
            true,
            false,
            json!({ "tier": "critical" }),
            "known",
        ),
    ] {
        world.repository("acme", name, archived, fork).await;
        world.properties("acme", name, properties, coverage).await;
    }
    let stage = [(day(-1), "1.0")];
    world
        .policy(
            POLICY,
            "1.0",
            json!([
                assignment("everyone", &["everyone"], &stage),
                assignment("tier", &["tiers"], &stage),
                assignment("team", &["teams"], &stage),
                assignment("flag", &["flagged"], &stage),
                assignment("listed", &["listed"], &stage),
                assignment("unmatched", &["other"], &stage),
            ]),
            json!({
                "everyone": { "type": "all" },
                "tiers": { "type": "attribute", "name": "tier", "values": ["low", "critical"] },
                "teams": { "type": "attribute", "name": "team", "values": ["b", "z"] },
                "flagged": { "type": "attribute", "name": "flag", "values": ["true"] },
                "listed": {
                    "type": "repositories",
                    "repositories": ["github.com/acme/forked", "github.com/acme/archived",
                                     "github.com/acme/unknown"]
                },
                "other": { "type": "attribute", "name": "tier", "values": ["Critical"] }
            }),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;

    let sets = |detail: Vec<Value>| -> Vec<String> {
        detail
            .iter()
            .map(|set| set["set"]["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        sets(world.detail("acme/critical", "1").await),
        ["everyone", "team", "tier"]
    );
    assert_eq!(
        sets(world.detail("acme/plain", "1").await),
        ["everyone", "flag", "tier"]
    );
    assert_eq!(
        sets(world.detail("acme/unknown", "1").await),
        ["everyone", "listed"]
    );
    assert_eq!(sets(world.detail("acme/forked", "1").await), ["listed"]);
    assert_eq!(world.detail("acme/archived", "1").await.len(), 0);
}

// @verifies REQ-0109, REQ-0162: several assignments and bindings of one set merge to the strictest minimum, the highest registered version applies and an unbound or foreign policy does not.
#[tokio::test]
async fn several_assignments_and_bindings_merge_to_the_strictest_minimum() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world.repository("other", "app", false, false).await;
    world
        .check("github.com/acme/app", &[("base", "2.0", true, true)])
        .await;
    let second = "github.com/governance/second";
    let third = "github.com/governance/third";
    world
        .policy(
            POLICY,
            "1.0",
            json!([
                assignment("base", &["everyone"], &[(day(-9), "1.0"), (day(60), "9.0")]),
                assignment("base", &["everyone"], &[(day(-5), "1.5")]),
            ]),
            everyone(),
        )
        .await;
    world
        .policy(
            POLICY,
            "1.1",
            json!([
                assignment("base", &["everyone"], &[(day(-9), "1.0"), (day(60), "9.0")]),
                assignment("base", &["everyone"], &[(day(-5), "1.5")]),
                assignment("base", &["everyone"], &[(day(-3), "2.0"), (day(10), "2.5")]),
            ]),
            everyone(),
        )
        .await;
    world
        .policy(
            second,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-20), "2.0")])]),
            everyone(),
        )
        .await;
    world
        .policy(
            third,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-20), "7.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.bind("acme", second, "bound").await;
    world.bind("acme", third, "bound").await;
    world.bind("acme", third, "unbound").await;
    world.bind("other", third, "bound").await;

    let sets = world.detail("acme/app", "1").await;
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["outcome"], "met");
    assert_eq!(sets[0]["minimum"]["version"], "2.0");
    // The earliest of the equal minimums wins: the second policy has been in force the longest.
    assert_eq!(sets[0]["minimum"]["date"], day(-20));
    assert_eq!(sets[0]["minimum"]["policy"]["source"], second);
    assert_eq!(
        sets[0]["announced"],
        json!([
            { "date": day(10), "minimum_version": "2.5", "ready": false },
            { "date": day(60), "minimum_version": "9.0", "ready": false }
        ])
    );

    // The policy bound by the other owner applies to that owner's repositories only.
    let other = world.detail("other/app", "1").await;
    assert_eq!(other[0]["minimum"]["version"], "7.0");
    assert_eq!(other[0]["outcome"], "no_evidence");
}

// @verifies REQ-0109: the read covers only repositories the viewer can see.
#[tokio::test]
async fn both_reads_are_scoped_to_the_viewer() {
    let (world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-1), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    sqlx::query(
        "insert into repository_access_users (repository_id, user_id, permission, administrator)
         values (identify_repository('github.com/acme/app'), 2, 'pull', false)",
    )
    .execute(&world.pool)
    .await
    .expect("list a second viewer");

    assert_eq!(world.detail("acme/app", "1").await.len(), 1);
    assert_eq!(world.detail("acme/app", "2").await.len(), 1);
    assert_eq!(world.detail("acme/app", "3").await.len(), 0);
    assert_eq!(world.detail("acme/missing", "1").await.len(), 0);
}

fn reason(set: &str, outcome: &str) -> Value {
    json!({ "set": rule_set(set), "outcome": outcome })
}

// @verifies REQ-0113: the overview reports the worst outcome in force with the Rule Sets that are not met, and a stage in force from its date needs no recomputation.
#[tokio::test]
async fn the_overview_summarizes_the_worst_outcome_in_force_from_the_kept_timeline() {
    let (mut world, _database) = World::start().await;
    for (owner, name, archived) in [
        ("acme", "silent", false),
        ("acme", "partial", false),
        ("acme", "complete", false),
        ("acme", "retired", true),
        ("other", "free", false),
    ] {
        world.repository(owner, name, archived, false).await;
    }
    world
        .policy(
            POLICY,
            "1.0",
            json!([
                assignment("base", &["everyone"], &[(day(-5), "1.0")]),
                assignment("extra", &["everyone"], &[(day(-5), "1.0")]),
                assignment("later", &["everyone"], &[(day(1), "1.0")])
            ]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.check("github.com/acme/silent", &[]).await;
    world
        .check("github.com/acme/partial", &[("base", "1.0", true, true)])
        .await;
    world
        .check(
            "github.com/acme/complete",
            &[("base", "1.0", true, true), ("extra", "1.2", true, true)],
        )
        .await;
    world
        .check("github.com/acme/retired", &[("base", "1.0", true, true)])
        .await;
    world.check("github.com/other/free", &[]).await;
    // Drop the evidence of one repository, so that it has none.
    sqlx::query(
        "delete from repository_current_attestations where repository_id = (select repository_id from repository_names where name = 'github.com/acme/silent')",
    )
    .execute(&world.pool)
    .await
    .expect("drop the evidence");

    let summaries = world.summaries("1").await;
    let summary = |name: &str| {
        summaries
            .iter()
            .find(|(repository, _)| repository == &format!("github.com/{name}"))
            .unwrap_or_else(|| panic!("{name} is in the overview"))
            .1
            .clone()
    };
    assert_eq!(
        summary("acme/silent"),
        json!({ "outcome": "no_evidence", "reasons": [
            reason("base", "no_evidence"), reason("extra", "no_evidence")
        ] })
    );
    assert_eq!(
        summary("acme/partial"),
        json!({ "outcome": "missing", "reasons": [reason("extra", "missing")] })
    );
    assert_eq!(
        summary("acme/complete"),
        json!({ "outcome": "met", "reasons": [] })
    );
    assert_eq!(summary("other/free"), Value::Null);
    assert!(
        summaries
            .iter()
            .all(|(name, _)| name != "github.com/acme/retired")
    );

    // Time passes: the row of today ages by two days and the row of the stage takes force a day ago.
    sqlx::query(
        "update repository_policy_summaries
         set applies_from = case when applies_from > $1::date then $2::date else $3::date end",
    )
    .bind(day(0))
    .bind(day(-1))
    .bind(day(-2))
    .execute(&world.pool)
    .await
    .expect("let the date arrive");
    let arrived = world
        .read("/v1/repositories/overview".to_owned(), "1")
        .await;
    let partial = arrived["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .find(|entry| entry["repository"] == "github.com/acme/partial")
        .expect("partial");
    assert_eq!(
        undated(partial["policy"].clone()),
        json!({ "outcome": "missing", "reasons": [
            reason("extra", "missing"), reason("later", "missing")
        ] })
    );
}

// @verifies REQ-0113, REQ-0080: a failing Rule Set of the summary names the first 10 members of
// the bound version its outcome rests on that do not pass and their number, none when that version
// is not registered.
#[tokio::test]
async fn a_failing_rule_set_of_the_summary_names_its_members() {
    let (mut world, _database) = World::start().await;
    for name in ["few", "many", "unregistered"] {
        world.repository("acme", name, false, false).await;
    }
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-5), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world
        .check(
            "github.com/acme/few",
            &[("base", "1.9", true, false), ("base", "1.10", true, false)],
        )
        .await;
    world
        .check("github.com/acme/many", &[("base", "1.0", true, false)])
        .await;
    world
        .check(
            "github.com/acme/unregistered",
            &[("base", "1.0", false, false)],
        )
        .await;
    let member = |id: &str| json!({ "source": SETS, "path": "checks", "id": id, "version": "1.0", "status": "FAIL" });
    let many: Vec<Value> = (0..12)
        .map(|number| member(&format!("rule-{number}")))
        .collect();
    for (repository, version, members) in [
        ("github.com/acme/few", "1.9", json!([member("older")])),
        ("github.com/acme/many", "1.0", json!(many)),
    ] {
        sqlx::query(
            "update repository_current_rule_set_completeness set non_passing_members = $3
             where repository_id = (select repository_id from repository_names where name = $1) and version = $2",
        )
        .bind(repository)
        .bind(version)
        .bind(members)
        .execute(&world.pool)
        .await
        .expect("name the members");
    }
    let summaries = world.summaries("1").await;
    let members: Vec<(&str, &Value)> = summaries
        .iter()
        .map(|(name, policy)| (name.as_str(), &policy["reasons"][0]["members"]))
        .collect();
    assert_eq!(
        members,
        [
            (
                "github.com/acme/few",
                &json!({ "total": 1, "entries": [member("lint")] })
            ),
            (
                "github.com/acme/many",
                &json!({ "total": 12, "entries": many[..10] })
            ),
            (
                "github.com/acme/unregistered",
                &json!({ "total": 0, "entries": [] })
            )
        ]
    );
    assert_eq!(world.summaries("2").await.len(), 0);
}

// @verifies REQ-0059: an entry states whether the custom properties of its repository are known.
#[tokio::test]
async fn the_overview_states_whether_the_custom_properties_are_known() {
    let (world, _database) = World::start().await;
    for name in ["known", "silent", "unknown"] {
        world.repository("acme", name, false, false).await;
    }
    world
        .properties("acme", "known", json!({ "tier": "gold" }), "known")
        .await;
    world
        .properties("acme", "unknown", json!({}), "unknown")
        .await;
    let coverage: Vec<Value> = world
        .policy_fields("properties_coverage", "1")
        .await
        .into_iter()
        .map(|(_, coverage)| coverage)
        .collect();
    assert_eq!(coverage, [json!("known"), Value::Null, json!("unknown")]);
}

/// A change of the overview's `policy_changes`.
fn change(date: &str, kind: &str, set: &str, minimum: &str, outcome: &str) -> Value {
    json!({
        "date": date, "kind": kind, "set": rule_set(set), "minimum_version": minimum,
        "outcome": outcome, "ready": matches!(outcome, "met" | "waived")
    })
}

// @verifies REQ-0179, REQ-0080: on request each visible repository lists every later stage that
// raises a minimum and every waiver end under a stage in force, with the outcome from then on.
#[tokio::test]
async fn the_overview_lists_every_later_policy_change_on_request() {
    let (mut world, _database) = World::start().await;
    for name in ["changing", "settled", "waived"] {
        world.repository("acme", name, false, false).await;
    }
    world.repository("steady", "calm", false, false).await;
    world
        .waiving_policy(
            POLICY,
            "1.0",
            json!([
                assignment(
                    "base",
                    &["everyone"],
                    &[(day(-5), "1.0"), (day(10), "2.0"), (day(20), "3.0")]
                ),
                // Weaker than the other assignment on its date, so it changes nothing.
                assignment("base", &["everyone"], &[(day(15), "1.5")]),
                assignment("extra", &["everyone"], &[(day(10), "1.0")]),
                assignment("late", &["everyone"], &[(day(30), "1.0")])
            ]),
            everyone(),
            json!([
                waiver("waived", "base", "Replaced soon.", &day(12)),
                // Ends before a stage requires the Rule Set.
                waiver("waived", "late", "Not needed yet.", &day(4))
            ]),
        )
        .await;
    world
        .policy(
            STEADY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-5), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.bind("steady", STEADY, "bound").await;
    let every = [
        ("base", "3.0", true, true),
        ("extra", "1.0", true, true),
        ("late", "1.0", true, true),
    ];
    world
        .check("github.com/acme/changing", &[("base", "2.0", true, true)])
        .await;
    world.check("github.com/acme/settled", &every).await;
    world
        .check("github.com/acme/waived", &[("base", "1.0", true, true)])
        .await;
    world.check("github.com/steady/calm", &every).await;
    keep_policy_requirements(&world.pool)
        .await
        .expect("keep the requirements");

    let read = world
        .read(
            "/v1/repositories/overview?policy_changes=true".to_owned(),
            "1",
        )
        .await;
    let changes: Vec<&Value> = read["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .map(|entry| &entry["policy_changes"])
        .collect();
    let stages = |base: &str, last: &str, other: &str| {
        json!([
            change(&day(10), "stage", "base", "2.0", base),
            change(&day(10), "stage", "extra", "1.0", other),
            change(&day(20), "stage", "base", "3.0", last),
            change(&day(30), "stage", "late", "1.0", other)
        ])
    };
    assert_eq!(changes[0], &stages("met", "outdated", "missing"));
    assert_eq!(changes[1], &stages("met", "met", "met"));
    assert_eq!(
        changes[2],
        &json!([
            change(&day(10), "stage", "base", "2.0", "waived"),
            change(&day(10), "stage", "extra", "1.0", "missing"),
            change(&day(12), "waiver_end", "base", "2.0", "outdated"),
            change(&day(20), "stage", "base", "3.0", "outdated"),
            change(&day(30), "stage", "late", "1.0", "missing")
        ])
    );
    assert_eq!(changes[3], &json!([]));
    let foreign = world
        .read(
            "/v1/repositories/overview?policy_changes=true".to_owned(),
            "2",
        )
        .await;
    assert_eq!(foreign["repositories"], json!([]));
    let without = world.overview_entry("acme/changing").await;
    assert!(without.get("policy_changes").is_none());
}

// @verifies REQ-0113: the summary of a repository the viewer cannot see is not read.
#[tokio::test]
async fn the_overview_summary_covers_only_visible_repositories() {
    let (world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-1), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    assert_eq!(world.summaries("1").await.len(), 1);
    assert_eq!(world.summaries("3").await.len(), 0);
}

const SUMMARY: &str = "/v1/policy-bindings/summary?platform=github&host=github.com&owner=acme";

impl World {
    async fn keep(&self) {
        keep_policy_requirements(&self.pool)
            .await
            .expect("keep the requirements");
    }

    async fn summary(&self, viewer: &'static str) -> Value {
        self.read(SUMMARY.to_owned(), viewer).await["policies"].clone()
    }

    async fn classes_of(&self, owner: &str, viewer: &'static str) -> Value {
        let path =
            format!("/v1/policy-bindings/summary?platform=github&host=github.com&owner={owner}");
        self.read(path, viewer).await["policies"][0]["classes"].clone()
    }

    async fn listed(&self, filter: &str, viewer: &'static str) -> Vec<String> {
        let body = self
            .read(format!("/v1/repositories/overview?{filter}"), viewer)
            .await;
        let mut names: Vec<String> = body["repositories"]
            .as_array()
            .expect("repositories")
            .iter()
            .map(|entry| entry["repository"].as_str().expect("repository").to_owned())
            .collect();
        names.sort();
        names
    }

    /// Seeds the repositories of one outcome each, bound to a policy with an assignment of the
    /// class `everyone` that has an announced stage, and one of a class that selects nothing.
    async fn graded(&mut self) {
        for name in ["evidence", "missing", "outdated", "failing", "met", "ready"] {
            self.repository("acme", name, false, false).await;
        }
        self.policy(
            POLICY,
            "1.0",
            json!([
                assignment(
                    "base",
                    &["everyone"],
                    &[(day(-30), "1.0"), (day(-1), "2.0"), (day(30), "3.0")]
                ),
                assignment("lonely", &["nobody"], &[(day(-1), "1.0")]),
                assignment("later", &["everyone"], &[(day(5), "1.0")]),
            ]),
            json!({
                "everyone": { "type": "all" },
                "nobody": { "type": "attribute", "name": "tier", "values": ["misspelled"] }
            }),
        )
        .await;
        self.bind("acme", POLICY, "bound").await;
        self.check("github.com/acme/missing", &[]).await;
        self.check("github.com/acme/outdated", &[("base", "1.5", true, true)])
            .await;
        self.check("github.com/acme/failing", &[("base", "2.0", true, false)])
            .await;
        self.check("github.com/acme/met", &[("base", "2.0.0", true, true)])
            .await;
        self.check("github.com/acme/ready", &[("base", "3.1", true, true)])
            .await;
        self.keep().await;
    }
}

fn filter(position: u32, outcome: Option<&str>) -> String {
    let mut query = format!(
        "policy_source=github.com%2Fgovernance%2Fpolicies&policy_path=.&policy_ref=refs%2Fheads%2Fmain&assignment={position}"
    );
    if let Some(outcome) = outcome {
        query.push_str("&outcome=");
        query.push_str(outcome);
    }
    query
}

// @verifies REQ-0114: the summary counts the repositories in scope, the outcomes against the stage in force and the readiness for the next stage per assignment, and each class with its members.
#[tokio::test]
async fn the_summary_counts_outcomes_readiness_and_class_members_per_assignment() {
    let (mut world, _database) = World::start().await;
    world.graded().await;

    let policies = world.summary("1").await;
    assert_eq!(policies.as_array().expect("policies").len(), 1);
    let policy = &policies[0];
    assert_eq!(
        (
            policy["source"].as_str(),
            policy["path"].as_str(),
            policy["ref"].as_str()
        ),
        (Some(POLICY), Some("."), Some(REF))
    );
    assert_eq!(policy["version"], "1.0");
    assert_eq!(
        policy["classes"],
        json!([
            { "id": "everyone", "type": "all", "members": 6 },
            { "id": "nobody", "type": "attribute", "members": 0, "unknown": 0 }
        ])
    );
    let assignments = policy["assignments"].as_array().expect("assignments");
    assert_eq!(assignments.len(), 3);
    assert_eq!(
        assignments[0],
        json!({
            "position": 0, "set": rule_set("base"), "classes": ["everyone"],
            "stage": { "date": day(-1), "minimum_version": "2.0" },
            "repositories": 6,
            "outcomes": {
                "no_evidence": 1, "missing": 1, "outdated": 1, "failing": 1, "waived": 0, "met": 2
            },
            "next": { "date": day(30), "minimum_version": "3.0", "ready": 1, "not_ready": 5 }
        })
    );
    assert_eq!(
        assignments[1],
        json!({
            "position": 1, "set": rule_set("lonely"), "classes": ["nobody"],
            "stage": { "date": day(-1), "minimum_version": "1.0" },
            "repositories": 0,
            "outcomes": {
                "no_evidence": 0, "missing": 0, "outdated": 0, "failing": 0, "waived": 0, "met": 0
            },
            "next": null
        })
    );
    assert_eq!(assignments[2]["stage"], Value::Null);
    assert_eq!(assignments[2]["outcomes"], Value::Null);
    assert_eq!(assignments[2]["repositories"], 6);
    assert_eq!(
        assignments[2]["next"],
        json!({ "date": day(5), "minimum_version": "1.0", "ready": 0, "not_ready": 6 })
    );
}

// @verifies REQ-0114: the outcomes are those against each assignment alone, the summary is one of the bound policies of the owner and follows the stage dates without a recomputation.
#[tokio::test]
async fn each_assignment_is_judged_against_its_own_stage_and_a_stage_takes_force_on_its_date() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world
        .check("github.com/acme/app", &[("base", "1.5", true, true)])
        .await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([
                assignment("base", &["everyone"], &[(day(-1), "1.0")]),
                assignment("base", &["everyone"], &[(day(-1), "2.0"), (day(2), "3.0")]),
            ]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.keep().await;

    let assignments = world.summary("1").await[0]["assignments"].clone();
    assert_eq!(assignments[0]["outcomes"]["met"], 1);
    assert_eq!(assignments[1]["outcomes"]["outdated"], 1);
    assert_eq!(assignments[1]["next"]["not_ready"], 1);

    sqlx::query(
        "update policy_state_assignment_stages set stage_date = $1::date where minimum_version = '3.0'",
    )
    .bind(day(0))
    .execute(&world.pool)
    .await
    .expect("let the date arrive");
    sqlx::query("update repository_policy_requirement_stages set stage_date = $1::date where minimum_version = '3.0'")
        .bind(day(0))
        .execute(&world.pool)
        .await
        .expect("let the date arrive in the kept rows");
    let arrived = world.summary("1").await[0]["assignments"][1].clone();
    assert_eq!(arrived["stage"]["minimum_version"], "3.0");
    assert_eq!(arrived["next"], Value::Null);
    assert_eq!(arrived["outcomes"]["outdated"], 1);
}

// @verifies REQ-0114: the summary covers only repositories the viewer can see and tells an owner the viewer cannot see from none.
#[tokio::test]
async fn the_summary_counts_only_repositories_the_viewer_can_see() {
    let (mut world, _database) = World::start().await;
    world.graded().await;
    sqlx::query(
        "insert into repository_access_users (repository_id, user_id, permission, administrator)
         values (identify_repository('github.com/acme/ready'), 2, 'pull', false)",
    )
    .execute(&world.pool)
    .await
    .expect("list a second viewer on one repository");

    let assignment = world.summary("2").await[0]["assignments"][0].clone();
    assert_eq!(assignment["repositories"], 1);
    assert_eq!(assignment["outcomes"]["met"], 1);
    assert_eq!(assignment["outcomes"]["missing"], 0);
    assert_eq!(assignment["next"]["ready"], 1);
    assert_eq!(world.summary("2").await[0]["classes"][0]["members"], 1);
    assert_eq!(world.summary("3").await, json!([]));
}

// @verifies REQ-0114: a property class counts the visible repositories whose property values are unknown, without archived repositories and forks, and other classes carry no such count.
#[tokio::test]
async fn the_summary_counts_unknown_properties_per_attribute_class() {
    let (world, _database) = World::start().await;
    let critical = json!({ "tier": "critical" });
    for (owner, name, archived, fork, coverage) in [
        ("known", "app", false, false, Some("known")),
        ("known", "lib", false, false, Some("known")),
        ("unknown", "app", false, false, Some("unknown")),
        ("unknown", "lib", false, false, Some("unknown")),
        ("acme", "app", false, false, Some("known")),
        ("acme", "lib", false, false, Some("unknown")),
        ("acme", "tool", false, false, Some("unknown")),
        ("acme", "old", true, false, Some("unknown")),
        ("acme", "copy", false, true, Some("unknown")),
        ("acme", "new", false, false, None),
    ] {
        world.repository(owner, name, archived, fork).await;
        if let Some(coverage) = coverage {
            let properties = if coverage == "known" {
                critical.clone()
            } else {
                json!({})
            };
            world.properties(owner, name, properties, coverage).await;
        }
    }
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment(
                "tier",
                &["tiers", "everyone", "listed"],
                &[(day(-1), "1.0")]
            )]),
            json!({
                "everyone": { "type": "all" },
                "tiers": { "type": "attribute", "name": "tier", "values": ["critical"] },
                "listed": { "type": "repositories", "repositories": ["github.com/acme/lib"] }
            }),
        )
        .await;
    for owner in ["known", "unknown", "acme"] {
        world.bind(owner, POLICY, "bound").await;
    }
    sqlx::query(
        "insert into repository_access_users (repository_id, user_id, permission, administrator)
         values (identify_repository('github.com/acme/app'), 2, 'pull', false),
                (identify_repository('github.com/acme/lib'), 2, 'pull', false)",
    )
    .execute(&world.pool)
    .await
    .expect("list a second viewer on two repositories");
    world.keep().await;

    let classes = |everyone: u32, listed: u32, tiers: u32, unknown: u32| {
        json!([
            { "id": "everyone", "type": "all", "members": everyone },
            { "id": "listed", "type": "repositories", "members": listed },
            { "id": "tiers", "type": "attribute", "members": tiers, "unknown": unknown }
        ])
    };
    assert_eq!(world.classes_of("known", "1").await, classes(2, 0, 2, 0));
    assert_eq!(world.classes_of("unknown", "1").await, classes(2, 0, 0, 2));
    assert_eq!(world.classes_of("acme", "1").await, classes(4, 1, 1, 2));
    assert_eq!(world.classes_of("acme", "2").await, classes(2, 1, 1, 1));
}

// @verifies REQ-0115: the overview lists the repositories of an assignment, of one outcome against it when given, and rejects incomplete or unknown filters.
#[tokio::test]
async fn the_overview_filters_by_assignment_and_outcome() {
    let (mut world, _database) = World::start().await;
    world.graded().await;
    let repositories = |names: &[&str]| -> Vec<String> {
        names
            .iter()
            .map(|name| format!("github.com/acme/{name}"))
            .collect()
    };

    assert_eq!(
        world.listed(&filter(0, None), "1").await,
        repositories(&["evidence", "failing", "met", "missing", "outdated", "ready"])
    );
    assert_eq!(
        world.listed(&filter(0, Some("met")), "1").await,
        repositories(&["met", "ready"])
    );
    assert_eq!(
        world.listed(&filter(0, Some("no_evidence")), "1").await,
        repositories(&["evidence"])
    );
    assert_eq!(
        world.listed(&filter(1, None), "1").await,
        Vec::<String>::new()
    );
    assert_eq!(
        world.listed(&filter(0, Some("met")), "3").await,
        Vec::<String>::new()
    );
    assert_eq!(world.listed("", "1").await.len(), 6);

    for query in [
        "assignment=0",
        "outcome=met",
        &filter(0, Some("great")),
        &filter(0, Some("")),
        "policy_source=&policy_path=.&policy_ref=refs%2Fheads%2Fmain&assignment=0",
        "policy_source=a&policy_path=.&policy_ref=r&assignment=-1",
    ] {
        let address = world.address;
        let path = format!("/v1/repositories/overview?{query}");
        let (status, _) =
            tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", "1")]))
                .await
                .expect("the read finishes");
        assert_eq!(status, 400, "{query}");
    }
}

// @verifies REQ-0142: over each class of an owner's bound policy the overview lists as many entries as the summary counts members, and over a property the repositories whose known value is or contains it, archived ones only with `include_archived`.
#[tokio::test]
async fn the_overview_filters_by_class_and_custom_property() {
    let (world, _database) = World::start().await;
    for (name, archived, fork, properties) in [
        ("app", false, false, Some(json!({ "tier": "critical" }))),
        (
            "lib",
            false,
            false,
            Some(json!({ "tier": ["low", "critical"] })),
        ),
        ("tool", false, false, Some(json!({ "tier": "low" }))),
        ("copy", false, true, Some(json!({ "tier": "critical" }))),
        ("old", true, false, Some(json!({ "tier": "critical" }))),
        ("new", false, false, None),
    ] {
        world.repository("acme", name, archived, fork).await;
        if let Some(properties) = properties {
            world.properties("acme", name, properties, "known").await;
        }
    }
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment(
                "tier",
                &["tiers", "everyone", "listed"],
                &[(day(-1), "1.0")]
            )]),
            json!({
                "everyone": { "type": "all" },
                "tiers": { "type": "attribute", "name": "tier", "values": ["critical"] },
                "listed": {
                    "type": "repositories",
                    "repositories": ["github.com/acme/copy", "github.com/acme/old"]
                }
            }),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.keep().await;

    let class = |id: &str| {
        format!(
            "class_source=github.com%2Fgovernance%2Fpolicies&class_path=.&class_ref=refs%2Fheads%2Fmain&class_id={id}"
        )
    };
    let repositories = |names: &[&str]| -> Vec<String> {
        names
            .iter()
            .map(|name| format!("github.com/acme/{name}"))
            .collect()
    };
    let classes = world.classes_of("acme", "1").await;
    for counted in classes.as_array().expect("classes") {
        let id = counted["id"].as_str().expect("id");
        for archived in ["", "&include_archived=true"] {
            assert_eq!(
                world
                    .listed(&format!("{}{archived}", class(id)), "1")
                    .await
                    .len() as u64,
                counted["members"].as_u64().expect("members"),
                "{id}{archived}"
            );
        }
    }
    assert_eq!(
        world.listed(&class("everyone"), "1").await,
        repositories(&["app", "lib", "new", "tool"])
    );
    assert_eq!(
        world.listed(&class("tiers"), "1").await,
        repositories(&["app", "lib"])
    );
    assert_eq!(
        world.listed(&class("listed"), "1").await,
        repositories(&["copy"])
    );
    assert_eq!(
        world.listed(&class("listed"), "3").await,
        Vec::<String>::new()
    );
    assert_eq!(
        world.listed("property=tier&value=critical", "1").await,
        repositories(&["app", "copy", "lib"])
    );
    assert_eq!(
        world
            .listed("property=tier&value=critical&include_archived=true", "1")
            .await,
        repositories(&["app", "copy", "lib", "old"])
    );
    assert_eq!(
        world.listed("property=tier&value=Critical", "1").await,
        Vec::<String>::new()
    );
    assert_eq!(
        world
            .listed(
                &format!("{}&property=tier&value=low", class("everyone")),
                "1"
            )
            .await,
        repositories(&["lib", "tool"])
    );
    assert_eq!(
        world
            .listed(&format!("{}&{}", class("tiers"), filter(0, None)), "1")
            .await,
        repositories(&["app", "lib"])
    );
    assert_eq!(
        world
            .listed(&format!("property=tier&value=low&{}", filter(0, None)), "1")
            .await,
        repositories(&["lib", "tool"])
    );
    assert_eq!(world.listed("", "1").await.len(), 5);

    for query in [
        "class_source=github.com%2Fgovernance%2Fpolicies&class_path=.&class_ref=refs%2Fheads%2Fmain"
            .to_owned(),
        "class_id=tiers".to_owned(),
        class("bad%20id"),
        class(&"x".repeat(129)),
        format!("{}&class_id=tiers", class("tiers")),
        "class_source=nowhere&class_path=.&class_ref=refs%2Fheads%2Fmain&class_id=tiers".to_owned(),
        "property=tier".to_owned(),
        "value=critical".to_owned(),
        "property=tier&value=".to_owned(),
        format!("property=tier&value={}", "v".repeat(76)),
        "property=tier&value=a%00b".to_owned(),
        "property=tier&property=tier&value=low".to_owned(),
    ] {
        let address = world.address;
        let path = format!("/v1/repositories/overview?{query}");
        let (status, _) =
            tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", "1")]))
                .await
                .expect("the read finishes");
        assert_eq!(status, 400, "{query}");
    }
}

const EXCEPTIONS: &str = "github.com/governance/exceptions";

fn waiver(repository: &str, set: &str, reason: &str, expires: &str) -> Value {
    json!({
        "repository": format!("github.com/acme/{repository}"), "rule_set": rule_set(set),
        "reason": reason, "expires": expires
    })
}

fn waived(set: &str, reason: &str, expires: &str) -> Value {
    json!({ "set": rule_set(set), "outcome": "waived", "reason": reason, "expires": expires })
}

// @verifies REQ-0117, REQ-0161, REQ-0164: a repositories class and a waiver select the synced repository whatever the case they name it in, entries that differ only in case select it once, and the read finds it in any case.
#[tokio::test]
async fn classes_and_waivers_name_repositories_in_any_case() {
    let (world, _database) = World::start().await;
    world.repository("acme", "my-repo", false, false).await;
    world
        .waiving_policy(
            POLICY,
            "1.0",
            json!([
                assignment("base", &["everyone"], &[(day(-1), "1.0")]),
                assignment("listed", &["listed"], &[(day(-1), "1.0")]),
            ]),
            json!({
                "everyone": { "type": "all" },
                "listed": {
                    "type": "repositories",
                    "repositories": ["github.com/Acme/My-Repo", "GitHub.com/acme/MY-REPO"]
                }
            }),
            json!([{
                "repository": "github.com/ACME/my-repo", "rule_set": rule_set("base"),
                "reason": "Written as displayed.", "expires": day(10)
            }]),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    keep_policy_requirements(&world.pool)
        .await
        .expect("keep the requirements");

    let values: Vec<String> =
        sqlx::query_scalar("select value from policy_state_class_values where class_id = 'listed'")
            .fetch_all(&world.pool)
            .await
            .expect("read the class values");
    assert_eq!(values, ["github.com/acme/my-repo"]);
    let detail = world.detail("Acme/My-Repo", "1").await;
    assert_eq!(
        detail
            .iter()
            .map(|set| (set["set"]["id"].clone(), set["outcome"].clone()))
            .collect::<Vec<_>>(),
        [
            (json!("base"), json!("waived")),
            (json!("listed"), json!("no_evidence"))
        ]
    );
}

// @verifies REQ-0109, REQ-0164, REQ-0113, REQ-0114, REQ-0115: a waiver in force waives its repository and Rule Set in every read until its expiry, the latest of several applies whichever bound policy declares it, its expiry is previewed, and a waiver without a requirement has no effect.
#[tokio::test]
async fn a_waiver_in_force_waives_its_repository_and_rule_set_until_it_expires() {
    let (mut world, _database) = World::start().await;
    for name in ["forked", "expired", "met"] {
        world.repository("acme", name, false, false).await;
    }
    world.repository("acme", "outside", false, true).await;
    world
        .waiving_policy(
            POLICY,
            "1.0",
            json!([
                assignment("base", &["everyone"], &[(day(-1), "2.0"), (day(30), "3.0")]),
                assignment("extra", &["everyone"], &[(day(-1), "1.0")]),
            ]),
            everyone(),
            json!([
                waiver("forked", "base", "Fork of a foreign project.", &day(10)),
                waiver("forked", "extra", "Fork without releases.", &day(10)),
                waiver("forked", "unrequired", "Nothing requires it.", &day(10)),
                waiver("expired", "base", "Replaced already.", &day(0)),
                waiver("met", "base", "Moving to 3.0.", &day(40)),
                waiver("outside", "base", "Outside every class.", &day(10)),
            ]),
        )
        .await;
    world
        .waiving_policy(
            EXCEPTIONS,
            "1.0",
            json!([]),
            json!({}),
            json!([waiver("forked", "base", "Upstream decides.", &day(20))]),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.bind("acme", EXCEPTIONS, "bound").await;
    world.check("github.com/acme/forked", &[]).await;
    world.check("github.com/acme/expired", &[]).await;
    world
        .check(
            "github.com/acme/met",
            &[("base", "3.1", true, true), ("extra", "1.0", true, true)],
        )
        .await;

    let policy =
        |source: &str| json!({ "source": source, "path": ".", "ref": REF, "version": "1.0" });
    let forked = world.detail("acme/forked", "1").await;
    assert_eq!(
        forked
            .iter()
            .map(|set| (set["set"]["id"].clone(), set["outcome"].clone()))
            .collect::<Vec<_>>(),
        [
            (json!("base"), json!("waived")),
            (json!("extra"), json!("waived"))
        ]
    );
    assert_eq!(
        without_state(forked[0].clone())["waiver"],
        json!({
            "reason": "Upstream decides.", "expires": day(20), "policy": policy(EXCEPTIONS),
            "ready": false
        })
    );
    assert_eq!(
        without_state(forked[1].clone())["waiver"],
        json!({
            "reason": "Fork without releases.", "expires": day(10), "policy": policy(POLICY),
            "ready": false
        })
    );
    let expired = world.detail("acme/expired", "1").await;
    assert_eq!(expired[0]["outcome"], "missing");
    assert_eq!(expired[0]["waiver"], Value::Null);
    let met = world.detail("acme/met", "1").await;
    assert_eq!(met[0]["outcome"], "waived");
    assert_eq!(met[0]["waiver"]["ready"], true);
    assert_eq!(met[1]["outcome"], "met");
    assert_eq!(met[1]["waiver"], Value::Null);
    assert_eq!(world.detail("acme/outside", "1").await, Vec::<Value>::new());

    let summaries = world.summaries("1").await;
    let summary = |name: &str| {
        summaries
            .iter()
            .find(|(repository, _)| repository == &format!("github.com/acme/{name}"))
            .unwrap_or_else(|| panic!("{name} is in the overview"))
            .1
            .clone()
    };
    assert_eq!(
        summary("forked"),
        json!({ "outcome": "waived", "reasons": [
            waived("base", "Upstream decides.", &day(20)),
            waived("extra", "Fork without releases.", &day(10))
        ] })
    );
    assert_eq!(
        summary("expired"),
        json!({ "outcome": "missing", "reasons": [
            reason("base", "missing"), reason("extra", "missing")
        ] })
    );
    assert_eq!(
        summary("met"),
        json!({ "outcome": "waived", "reasons": [waived("base", "Moving to 3.0.", &day(40))] })
    );
    assert_eq!(summary("outside"), Value::Null);

    let timeline: Vec<(String, String)> = sqlx::query_as(
        "select applies_from::text, outcome from repository_policy_summaries
         where repository_id = (select repository_id from repository_names where name = 'github.com/acme/forked') order by applies_from",
    )
    .fetch_all(&world.pool)
    .await
    .expect("the timeline");
    assert_eq!(
        timeline,
        [
            (day(0), "waived".to_owned()),
            (day(10), "missing".to_owned()),
            (day(20), "missing".to_owned()),
            (day(30), "missing".to_owned())
        ]
    );

    let policies = world.summary("1").await;
    let counts = |position: usize| {
        policies
            .as_array()
            .expect("policies")
            .iter()
            .find(|policy| policy["source"] == POLICY)
            .expect("the policy")["assignments"][position]["outcomes"]
            .clone()
    };
    assert_eq!(
        counts(0),
        json!({ "no_evidence": 0, "missing": 1, "outdated": 0, "failing": 0, "waived": 2, "met": 0 })
    );
    assert_eq!(
        counts(1),
        json!({ "no_evidence": 0, "missing": 1, "outdated": 0, "failing": 0, "waived": 1, "met": 1 })
    );
    assert_eq!(
        world.listed(&filter(0, Some("waived")), "1").await,
        ["github.com/acme/forked", "github.com/acme/met"]
    );
}

// @verifies REQ-0113: the overview reports the next change of the summary with its date, outcome and reasons, for a stage the repository is ready or not ready for, an expiring waiver and a first stage still ahead, and none without a later change.
#[tokio::test]
async fn the_overview_reports_the_next_change_of_the_summary() {
    let (mut world, _database) = World::start().await;
    for (owner, name) in [
        ("acme", "ready"),
        ("acme", "unready"),
        ("acme", "waived"),
        ("steady", "settled"),
        ("rollout", "first"),
    ] {
        world.repository(owner, name, false, false).await;
    }
    world
        .waiving_policy(
            POLICY,
            "1.0",
            json!([assignment(
                "base",
                &["everyone"],
                &[(day(-5), "1.0"), (day(10), "2.0")]
            )]),
            everyone(),
            json!([waiver("waived", "base", "Replaced soon.", &day(4))]),
        )
        .await;
    world
        .policy(
            STEADY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-5), "1.0")])]),
            everyone(),
        )
        .await;
    world
        .policy(
            ROLLOUT,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(7), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.bind("steady", STEADY, "bound").await;
    world.bind("rollout", ROLLOUT, "bound").await;
    world
        .check("github.com/acme/ready", &[("base", "2.0", true, true)])
        .await;
    world
        .check("github.com/acme/unready", &[("base", "1.0", true, true)])
        .await;
    world.check("github.com/acme/waived", &[]).await;
    world
        .check("github.com/steady/settled", &[("base", "1.0", true, true)])
        .await;
    world.check("github.com/rollout/first", &[]).await;

    let summaries = world.summaries("1").await;
    let next = world.policy_fields("policy_next", "1").await;
    let field = |fields: &[(String, Value)], name: &str| {
        fields
            .iter()
            .find(|(repository, _)| repository == &format!("github.com/{name}"))
            .unwrap_or_else(|| panic!("{name} is in the overview"))
            .1
            .clone()
    };
    assert_eq!(
        field(&next, "acme/ready"),
        json!({ "date": day(10), "outcome": "met", "reasons": [] })
    );
    assert_eq!(
        field(&next, "acme/unready"),
        json!({ "date": day(10), "outcome": "outdated", "reasons": [reason("base", "outdated")] })
    );
    assert_eq!(
        field(&summaries, "acme/waived"),
        json!({ "outcome": "waived", "reasons": [waived("base", "Replaced soon.", &day(4))] })
    );
    assert_eq!(
        field(&next, "acme/waived"),
        json!({ "date": day(4), "outcome": "missing", "reasons": [reason("base", "missing")] })
    );
    assert_eq!(
        field(&summaries, "steady/settled"),
        json!({ "outcome": "met", "reasons": [] })
    );
    assert_eq!(field(&next, "steady/settled"), Value::Null);
    assert_eq!(field(&summaries, "rollout/first"), Value::Null);
    assert_eq!(
        field(&next, "rollout/first"),
        json!({ "date": day(7), "outcome": "missing", "reasons": [reason("base", "missing")] })
    );
}

const STEADY: &str = "github.com/governance/steady";
const ROLLOUT: &str = "github.com/governance/rollout";

type Interval = (
    String,
    Option<String>,
    String,
    Option<i32>,
    DateTime<Utc>,
    bool,
);

impl World {
    /// The state intervals of a repository as `(dimension, Rule Set ID, outcome, step, valid_from,
    /// forecast)`, in the order they apply.
    async fn intervals(&self, repository: &str) -> Vec<Interval> {
        sqlx::query_as(
            "select dimension, rule_set_id, outcome, step, valid_from, forecast
             from repository_state_intervals
             where repository_id = (select repository_id from repository_names where name = $1)
             order by dimension, rule_set_id, valid_from, id",
        )
        .bind(format!("github.com/{repository}"))
        .fetch_all(&self.pool)
        .await
        .expect("read the intervals")
    }

    /// A fresh heartbeat of the owner and the observed head of the repository with the number of
    /// observations since its evidenced head and the first of them.
    async fn observed(&self, name: &str, since_evidence: i64, first_uncovered_at: DateTime<Utc>) {
        sqlx::query(
            "with heartbeat as (
                 insert into collector_heartbeats (sender, platform, host, scope, completed_at)
                 values ('test', 'github', 'github.com', 'acme/*', now())
                 on conflict (sender, platform, host, scope) do update set completed_at = now()
             ), head as (
                 insert into repository_current_heads
                     (repository_id, branch, commit_sha, committed_at, observed_at)
                 values (identify_repository('github.com/acme/' || $1), 'main', $4, now(), now())
                 on conflict (repository_id) do nothing
             )
             insert into repository_current_observation_gaps
                 (repository_id, first_uncovered_at, observed_heads_since_evidence)
             values (identify_repository('github.com/acme/' || $1), $3, $2)
             on conflict (repository_id) do update set
                 first_uncovered_at = excluded.first_uncovered_at,
                 observed_heads_since_evidence = excluded.observed_heads_since_evidence",
        )
        .bind(name)
        .bind(since_evidence)
        .bind((since_evidence > 0).then_some(first_uncovered_at))
        .bind(COMMIT)
        .execute(&self.pool)
        .await
        .expect("store the observation");
    }

    async fn overview_entry(&self, repository: &str) -> Value {
        let body = self.read("/v1/repositories/overview".to_owned(), "1").await;
        body["repositories"]
            .as_array()
            .expect("repositories")
            .iter()
            .find(|entry| entry["repository"] == format!("github.com/{repository}"))
            .unwrap_or_else(|| panic!("{repository} is in the overview"))
            .clone()
    }
}

fn since(value: &Value) -> Option<DateTime<Utc>> {
    value["since"].as_str().map(|since| {
        DateTime::parse_from_rfc3339(since)
            .expect("an RFC 3339 time")
            .to_utc()
    })
}

fn midnight(offset: i64) -> DateTime<Utc> {
    (Utc::now().date_naive() + TimeDelta::days(offset))
        .and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
}

// @verifies REQ-0113, REQ-0112: `unmet_since` is kept with each summary row as the earliest start among the failing, missing or outdated Rule Sets, equal to the `since` of the repository policy read, ignores waived ones, and is null for `met` and for only waived reasons; a later row is dated by its forecast start.
#[tokio::test]
async fn the_overview_dates_since_when_the_policy_is_unmet() {
    let (mut world, _database) = World::start().await;
    for name in ["app", "fine", "excused"] {
        world.repository("acme", name, false, false).await;
    }
    world
        .waiving_policy(
            POLICY,
            "1.0",
            json!([
                assignment("first", &["everyone"], &[(day(-1), "1.0")]),
                assignment("second", &["everyone"], &[(day(-1), "2.0")]),
                assignment("third", &["everyone"], &[(day(-1), "1.0")]),
                assignment("later", &["everyone"], &[(day(2), "2.0")]),
            ]),
            everyone(),
            json!([
                waiver("app", "third", "Replaced next quarter.", &day(10)),
                waiver("excused", "first", "Replaced next quarter.", &day(10)),
            ]),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world
        .check(
            "github.com/acme/app",
            &[
                ("first", "1.0", true, false),
                ("second", "1.0", true, true),
                ("third", "1.0", true, false),
                ("later", "2.0", true, true),
            ],
        )
        .await;
    world
        .check(
            "github.com/acme/fine",
            &[
                ("first", "1.0", true, true),
                ("second", "2.0", true, true),
                ("third", "1.0", true, true),
                ("later", "1.0", true, true),
            ],
        )
        .await;
    world
        .check(
            "github.com/acme/excused",
            &[
                ("first", "1.0", true, false),
                ("second", "2.0", true, true),
                ("third", "1.0", true, true),
                ("later", "2.0", true, true),
            ],
        )
        .await;
    world.keep().await;
    for (set, days) in [("first", -5), ("second", -3), ("third", -10)] {
        sqlx::query(
            "update repository_state_intervals set valid_from = $1
             where dimension = 'rule_set' and rule_set_id = $2 and forecast = false",
        )
        .bind(midnight(days))
        .bind(set)
        .execute(&world.pool)
        .await
        .expect("date the outcomes");
    }
    world.keep().await;

    let unmet_since = |entry: &Value| {
        let policy = &entry["policy"];
        assert!(policy.get("unmet_since").is_some(), "{entry}");
        policy["unmet_since"].as_str().map(|since| {
            DateTime::parse_from_rfc3339(since)
                .expect("an RFC 3339 time")
                .to_utc()
        })
    };
    let app = world.overview_entry("acme/app").await;
    assert_eq!(app["policy"]["outcome"], "outdated");
    assert_eq!(
        unmet_since(&app),
        Some(midnight(-5)),
        "first, not the waived third"
    );
    assert_eq!(
        app["conditions"]["full"],
        json!({
            "state": "to_fix", "reason": "requirement", "since": app["policy"]["unmet_since"]
        })
    );
    assert!(app["policy_next"].get("unmet_since").is_none(), "{app}");
    let detail = world.detail("acme/app", "1").await;
    let first = detail
        .iter()
        .find(|set| set["set"]["id"] == "first")
        .expect("the first Rule Set");
    assert_eq!(since(first), unmet_since(&app));
    let fine = world.overview_entry("acme/fine").await;
    assert_eq!(fine["policy"]["outcome"], "met");
    assert_eq!(unmet_since(&fine), None);
    let excused = world.overview_entry("acme/excused").await;
    assert_eq!(excused["policy"]["outcome"], "waived");
    assert_eq!(unmet_since(&excused), None);

    let (outcome, dated): (String, Option<DateTime<Utc>>) = sqlx::query_as(
        "select outcome, unmet_since from repository_policy_summaries
         where repository_id = (select repository_id from repository_names where name = 'github.com/acme/fine') and applies_from = $1::date",
    )
    .bind(day(2))
    .fetch_one(&world.pool)
    .await
    .expect("the row that takes force later");
    assert_eq!((outcome, dated), ("outdated".to_owned(), Some(midnight(2))));
}

// @verifies REQ-0113, REQ-0168: a summary row kept before the date existed reads `unmet_since` as null until the backfill recomputes it.
#[tokio::test]
async fn a_summary_kept_before_the_date_reads_null_until_the_backfill() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment("first", &["everyone"], &[(day(-1), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world
        .check("github.com/acme/app", &[("first", "1.0", true, false)])
        .await;
    world.keep().await;
    sqlx::query("update repository_policy_summaries set unmet_since = null")
        .execute(&world.pool)
        .await
        .expect("forget the dates as before the field");

    let before = world.overview_entry("acme/app").await;
    backfill::run_pending(&world.pool, &OverviewConfig::default())
        .await
        .expect("backfill");
    let after = world.overview_entry("acme/app").await;

    assert_eq!(before["policy"]["outcome"], "failing");
    assert_eq!(before["policy"]["unmet_since"], Value::Null);
    let detail = world.detail("acme/app", "1").await;
    assert_eq!(
        after["policy"]["unmet_since"].as_str().map(|since| {
            DateTime::parse_from_rfc3339(since)
                .expect("an RFC 3339 time")
                .to_utc()
        }),
        since(&detail[0])
    );
    assert!(since(&detail[0]).is_some());
}

// @verifies REQ-0121, REQ-0059: the status history starts with a first interval, appends one only on a change of state or verdict, and dates the status in the overview.
#[tokio::test]
async fn the_status_history_records_changes_only_and_dates_the_status_in_the_overview() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world.check("github.com/acme/app", &[]).await;
    world.observed("app", 0, Utc::now()).await;
    assert_eq!(since(&world.overview_entry("acme/app").await), None);

    world.keep().await;
    world.keep().await;
    let first = world.intervals("acme/app").await;
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(
        (
            first[0].0.as_str(),
            first[0].2.as_str(),
            first[0].3,
            first[0].5
        ),
        ("status", "current:PASS", None, false)
    );

    sqlx::query("update repository_current_attestations set overall = 'FAIL'")
        .execute(&world.pool)
        .await
        .expect("fail the check");
    world.keep().await;
    let changed = world.intervals("acme/app").await;
    assert_eq!(
        changed
            .iter()
            .map(|interval| interval.2.as_str())
            .collect::<Vec<_>>(),
        ["current:PASS", "current:FAIL"]
    );
    assert!(changed[1].4 > changed[0].4);
    assert_eq!(
        since(&world.overview_entry("acme/app").await),
        Some(changed[1].4)
    );

    sqlx::query("update collector_heartbeats set completed_at = now() - interval '2 hours'")
        .execute(&world.pool)
        .await
        .expect("let the heartbeat go stale");
    assert_eq!(since(&world.overview_entry("acme/app").await), None);
}

// @verifies REQ-0122, REQ-0059: a pending head forecasts each overdue step, and evidence that arrives before them replaces the forecasts.
#[tokio::test]
async fn a_pending_head_forecasts_its_overdue_steps_until_evidence_replaces_them() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world.check("github.com/acme/app", &[]).await;
    // PostgreSQL keeps microseconds, while Utc::now() carries nanoseconds on Linux.
    let pending_since = (Utc::now() - TimeDelta::minutes(30)).trunc_subsecs(6);
    world.observed("app", 1, pending_since).await;

    world.keep().await;
    let forecast = world.intervals("acme/app").await;
    let overdue_from = pending_since + TimeDelta::hours(1);
    let expected_steps = [
        (1, overdue_from),
        (2, overdue_from + TimeDelta::days(1)),
        (3, overdue_from + TimeDelta::days(3)),
        (4, overdue_from + TimeDelta::days(7)),
    ];
    assert_eq!(
        (forecast[0].2.as_str(), forecast[0].5),
        ("pending:PASS", false)
    );
    assert_eq!(
        forecast[1..]
            .iter()
            .map(|interval| (interval.2.as_str(), interval.3, interval.4, interval.5))
            .collect::<Vec<_>>(),
        expected_steps
            .iter()
            .map(|&(step, valid_from)| ("overdue:PASS", Some(step), valid_from, true))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        since(&world.overview_entry("acme/app").await),
        Some(forecast[0].4)
    );

    world.observed("app", 0, pending_since).await;
    world.keep().await;
    let replaced = world.intervals("acme/app").await;
    assert_eq!(
        replaced
            .iter()
            .map(|interval| (interval.2.as_str(), interval.5))
            .collect::<Vec<_>>(),
        [("pending:PASS", false), ("current:PASS", false)]
    );
}

// @verifies REQ-0121, REQ-0122, REQ-0109: the outcome of a required Rule Set is recorded on change with a forecast for a later stage, a later change replaces the forecast, the end of the requirement closes it, and the policy read dates the outcome.
#[tokio::test]
async fn the_outcome_history_of_a_rule_set_forecasts_stages_and_dates_the_policy_read() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world
        .check("github.com/acme/app", &[("base", "1.0", true, true)])
        .await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment(
                "base",
                &["everyone"],
                &[(day(-1), "1.0"), (day(2), "2.0")]
            )]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    assert_eq!(since(&world.detail("acme/app", "1").await[0]), None);

    world.keep().await;
    world.keep().await;
    let first = world.intervals("acme/app").await;
    let rule_set = |intervals: &[Interval]| {
        intervals
            .iter()
            .filter(|interval| interval.0 == "rule_set")
            .map(|interval| (interval.1.clone(), interval.2.clone(), interval.5))
            .collect::<Vec<_>>()
    };
    let base = Some("base".to_owned());
    assert_eq!(
        rule_set(&first),
        [
            (base.clone(), "met".to_owned(), false),
            (base.clone(), "outdated".to_owned(), true)
        ]
    );
    assert_eq!(first[1].4, midnight(2));
    assert_eq!(
        since(&world.detail("acme/app", "1").await[0]),
        Some(first[0].4)
    );

    sqlx::query(
        "insert into repository_current_rule_set_completeness
             (repository_id, rule_set_source, rule_set_path, rule_set_id, version, attestation_id,
              registered, complete)
         select repository_id, rule_set_source, rule_set_path, rule_set_id, '2.0', attestation_id, true, true
         from repository_current_rule_set_completeness",
    )
    .execute(&world.pool)
    .await
    .expect("bind 2.0 as well");
    world.keep().await;
    assert_eq!(
        rule_set(&world.intervals("acme/app").await),
        [(base.clone(), "met".to_owned(), false)]
    );

    sqlx::query("update repository_current_rule_set_completeness set complete = false")
        .execute(&world.pool)
        .await
        .expect("fail the Rule Set");
    world.keep().await;
    let failing = world.intervals("acme/app").await;
    assert_eq!(
        rule_set(&failing),
        [
            (base.clone(), "met".to_owned(), false),
            (base.clone(), "failing".to_owned(), false)
        ]
    );
    assert_eq!(
        since(&world.detail("acme/app", "1").await[0]),
        Some(failing[1].4)
    );

    world.bind("acme", POLICY, "unbound").await;
    world.keep().await;
    assert_eq!(
        rule_set(&world.intervals("acme/app").await)
            .last()
            .map(|interval| interval.1.as_str()),
        Some("not_required")
    );
}

// @verifies REQ-0122, REQ-0109: a forecast whose date has passed stays as the interval in force, and a recompute after the date appends nothing.
#[tokio::test]
async fn a_forecast_stage_date_that_passes_becomes_the_interval_in_force() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "app", false, false).await;
    world
        .check("github.com/acme/app", &[("base", "1.0", true, true)])
        .await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(2), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world.keep().await;
    let announced = world.intervals("acme/app").await;
    let rule_set: Vec<_> = announced
        .iter()
        .filter(|interval| interval.0 == "rule_set")
        .collect();
    assert_eq!(rule_set.len(), 1, "{announced:?}");
    assert_eq!(
        (rule_set[0].2.as_str(), rule_set[0].4, rule_set[0].5),
        ("met", midnight(2), true)
    );
    assert_eq!(since(&world.detail("acme/app", "1").await[0]), None);

    // Three days pass: the stage and the forecast move into the past.
    sqlx::raw_sql(
        "update repository_state_intervals set valid_from = valid_from - interval '3 days';
         update policy_state_assignment_stages set stage_date = stage_date - 3;",
    )
    .execute(&world.pool)
    .await
    .expect("move the stage and the forecast into the past");
    world.keep().await;
    let passed = world.intervals("acme/app").await;
    let rule_set: Vec<_> = passed
        .iter()
        .filter(|interval| interval.0 == "rule_set")
        .collect();
    assert_eq!(rule_set.len(), 1, "{passed:?}");
    assert_eq!(
        (rule_set[0].2.as_str(), rule_set[0].4, rule_set[0].5),
        ("met", midnight(-1), true)
    );
    assert_eq!(
        since(&world.detail("acme/app", "1").await[0]),
        Some(midnight(-1))
    );
}

// @verifies REQ-0109: the policy read names the newest check attestation the outcomes rest on.
#[tokio::test]
async fn the_policy_read_names_the_check_attestation_of_the_overview() {
    let (mut world, _database) = World::start().await;
    world.repository("acme", "checked", false, false).await;
    world.repository("acme", "bare", false, false).await;
    world.repository("acme", "archived", true, false).await;
    world
        .policy(
            POLICY,
            "1.0",
            json!([assignment("base", &["everyone"], &[(day(-1), "1.0")])]),
            everyone(),
        )
        .await;
    world.bind("acme", POLICY, "bound").await;
    world
        .check("github.com/acme/checked", &[("base", "1.0", true, true)])
        .await;
    world.check("github.com/acme/archived", &[]).await;

    let first = world.latest_check("acme/checked", "1").await;
    assert_eq!(first["overall"], "PASS");
    assert_eq!(first["commit"], COMMIT);
    assert_eq!(first, world.overview_check("acme/checked", "1").await);
    let kept: String = sqlx::query_scalar(
        "select attestation_id::text from repository_current_rule_set_completeness
         where repository_id = (select repository_id from repository_names where name = 'github.com/acme/checked')",
    )
    .fetch_one(&world.pool)
    .await
    .expect("the kept completeness");
    assert_eq!(first["id"], kept);

    sqlx::query(
        "with stored as (
             insert into attestations
                 (id, sender, repository, commit_sha, execution_points, overall, schema_version, document,
                  repository_id)
             values ('0192f0a0-0000-7000-8000-00000000ffff'::uuid, 'ci', 'github.com/acme/checked', $1,
                     array['check'], 'FAIL', 1, '{}', identify_repository('github.com/acme/checked'))
         )
         insert into repository_current_attestations
             (repository_id, execution_points, context, attestation_id, sender, commit_sha, overall, received_at)
         values (identify_repository('github.com/acme/checked'), array['check'], 'nightly',
                 '0192f0a0-0000-7000-8000-00000000ffff'::uuid, 'ci', $1, 'FAIL', now() + interval '1 hour')",
    )
    .bind(COMMIT)
    .execute(&world.pool)
    .await
    .expect("receive a newer check attestation under another context");
    let second = world.latest_check("acme/checked", "1").await;
    assert_ne!(second["id"], first["id"]);
    assert_eq!(second["overall"], "FAIL");
    assert_eq!(second, world.overview_check("acme/checked", "1").await);

    assert_eq!(world.latest_check("acme/bare", "1").await, Value::Null);
    assert_eq!(world.latest_check("acme/unknown", "1").await, Value::Null);
    assert_eq!(world.latest_check("acme/archived", "1").await, Value::Null);
    assert_eq!(world.latest_check("acme/checked", "2").await, Value::Null);
}
