mod support {
    pub mod envelope;
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
    pub mod registered_checks;
    pub mod registered_rules;
}

use chrono::{DateTime, Duration, NaiveDate, TimeDelta, Utc};
use ledger::http;
use serde_json::{Value, json};
use sqlx::{PgPool, types::Json};
use std::net::SocketAddr;
use support::envelope::attestation_with_results;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use support::registered_checks::{RegisteredCheck, attestation_envelope, check_result};
use support::registered_rules::check_digest;
use tokio::net::TcpListener;

const POLICY: &str = "github.com/governance/policies";
const SETS: &str = "github.com/standards/sets";
const REF: &str = "refs/heads/main";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

type Row = (
    String,
    String,
    bool,
    String,
    String,
    String,
    i32,
    NaiveDate,
    String,
);

// The scope of the evaluation, as the detail read of an owner's repository includes it, over every
// repository of the inventory, joined with its stages and the evidence of its repository.
const FRESH: &str = concat!(
    "with repositories as (
         select platform, host, owner, repository_id,
         archived or gone_at is not null as archived, fork from repository_inventory
     ), ",
    include_str!("../src/policy_members.sql"),
    ", ",
    include_str!("../src/policy_scope.sql"),
    "
     select distinct (select name from public.repositories where id = s.repository_id), s.rule_set_id,
            exists (select 1 from repository_current_attestations as a
                    where a.repository_id = s.repository_id and a.execution_points @> array['check']),
            s.source, s.ref, p.version, s.position, t.stage_date, t.minimum_version
     from scoped as s
     join policy_states as p on p.id = s.state_id
     join policy_state_assignment_stages as t
       on (t.state_id, t.position) = (s.state_id, s.position)
     order by 1, 2, 4, 5, 7, 8"
);

const KEPT: &str = "
    select (select name from public.repositories where id = r.repository_id), r.rule_set_id, r.evidenced,
           repository_name(p.repository_id), p.ref,
           p.version, s.assignment, s.stage_date, s.minimum_version
    from repository_policy_requirements as r
    join repository_policy_requirement_stages as s
      using (repository_id, rule_set_source, rule_set_path, rule_set_id)
    join policy_states as p on p.id = s.policy_state
    order by 1, 2, 4, 5, 7, 8";

type Summary = (String, String, Json<Value>);

// The summary of each repository at a date, from a fresh evaluation of the scope at that date.
const FRESH_SUMMARY: &str = concat!(
    "with repositories as (
         select platform, host, owner, repository_id,
         archived or gone_at is not null as archived, fork from repository_inventory
     ), ",
    include_str!("../src/policy_members.sql"),
    ", ",
    include_str!("../src/policy_scope.sql"),
    ", evaluation_date as (select $1::date as day), ",
    include_str!("../src/policy_evaluation.sql"),
    ", ",
    include_str!("../src/policy_outcome.sql"),
    "
     select (select name from public.repositories where id = repository_id),
            case when bool_or(outcome = 'no_evidence') then 'no_evidence'
                 when bool_or(outcome = 'missing') then 'missing'
                 when bool_or(outcome = 'outdated') then 'outdated'
                 when bool_or(outcome = 'failing') then 'failing'
                 when bool_or(outcome = 'waived') then 'waived' else 'met' end,
            coalesce(jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
                'set', jsonb_build_object('source', rule_set_source, 'path', rule_set_path, 'id', rule_set_id),
                'outcome', outcome, 'reason', waiver_reason, 'expires', waiver_expires::text
            )) order by array_position(array['no_evidence', 'missing', 'outdated', 'failing', 'waived'], outcome),
                       rule_set_source, rule_set_path, rule_set_id) filter (where outcome <> 'met'), '[]'::jsonb)
     from evaluated
     group by repository_id
     order by 1"
);

// The waivers of a fresh evaluation of the scope, of every date, that the kept requirements keep.
const FRESH_WAIVERS: &str = concat!(
    "with repositories as (
         select platform, host, owner, repository_id,
         archived or gone_at is not null as archived, fork from repository_inventory
     ), ",
    include_str!("../src/policy_members.sql"),
    ", ",
    include_str!("../src/policy_scope.sql"),
    ", evaluation_date as (select date '0001-01-01' as day), ",
    include_str!("../src/policy_evaluation.sql"),
    "
     select (select name from public.repositories where id = w.repository_id), rule_set_id, policy_source, p.version, reason, expires::text
     from waivers as w
     join policy_states as p on p.id = policy_state
     where (w.repository_id, rule_set_source, rule_set_path, rule_set_id) in (
         select repository_id, rule_set_source, rule_set_path, rule_set_id from scoped)
     order by 1, 2"
);

const KEPT_WAIVERS: &str = "
    select (select name from public.repositories where id = w.repository_id), w.rule_set_id,
           repository_name(p.repository_id), p.version, w.reason, w.expires::text
    from repository_policy_waivers as w
    join policy_states as p on p.id = w.policy_state
    order by 1, 2";

type Waiver = (String, String, String, String, String, String);

// The newest kept row of each repository that applies at the date.
// Instances of the release before join the kept rows with a binding by the name it was bound under.
const KEPT_UNDER_ANOTHER_NAME: &str = "
    select count(*) from (
        select policy_source, policy_path, policy_ref from repository_policy_requirement_stages
        union all
        select policy_source, policy_path, policy_ref from repository_policy_waivers
    ) as kept
    where (policy_source, policy_path, policy_ref) is distinct from ($1, '.', $2)";

const KEPT_SUMMARY: &str = "
    select distinct on (name) name, outcome, reasons
    from repository_policy_summaries join repositories on id = repository_id
    where applies_from <= $1::date
    order by name, applies_from desc";

fn day(offset: i64) -> String {
    (Utc::now().date_naive() + TimeDelta::days(offset)).to_string()
}

struct World {
    pool: PgPool,
    address: SocketAddr,
    syncs: i64,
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
                syncs: 0,
            },
            database,
        )
    }

    async fn submit(&self, route: &'static str, body: Value) -> (u16, String) {
        let address = self.address;
        tokio::task::spawn_blocking(move || post(address, route, &body.to_string()))
            .await
            .expect("write completes")
    }

    /// Each sync is later than the one before, so that it is applied.
    fn next_sync_time(&mut self) -> DateTime<Utc> {
        self.syncs += 1;
        sync_now() - Duration::minutes(30) + Duration::seconds(self.syncs)
    }

    /// A sync of the whole owner.
    async fn sync(&mut self, owner: &str, repositories: &[Repository]) {
        let completed_at = self.next_sync_time();
        let entries: Vec<Value> = repositories
            .iter()
            .map(|repository| {
                let mut entry = inventory_entry(
                    repository.name,
                    repository.archived,
                    &access(
                        "all",
                        completed_at,
                        &[user(1, "pull", false), user(5, "admin", true)],
                    ),
                );
                entry["fork"] = json!(repository.fork);
                entry["properties"] = repository.properties.clone();
                entry
            })
            .collect();
        let mut body = sync_body(&format!("{owner}/*"), completed_at, &entries, &[]);
        body["owner_administrators"] =
            json!({ "coverage": "known", "read_at": completed_at, "users": [5] });
        let (status, receipt) = post_sync_body(self.address, &body).await;
        assert_eq!(status, 204, "{receipt}");
    }

    async fn register(&self, version: &str, classes: Value, assignments: Value) {
        self.register_waiving(version, classes, assignments, json!([]))
            .await;
    }

    async fn register_waiving(
        &self,
        version: &str,
        classes: Value,
        assignments: Value,
        waivers: Value,
    ) {
        let (status, body) = self
            .submit(
                "/v1/policy-registrations",
                json!({
                    "sender": POLICY, "ref": REF,
                    "policies": [{
                        "source": POLICY, "path": ".", "version": version, "commit": COMMIT,
                        "document": {
                            "kind": "please-behave/policy", "format": 2, "version": version,
                            "classes": classes, "assignments": assignments,
                            "waivers": waivers
                        }
                    }]
                }),
            )
            .await;
        assert_eq!(status, 200, "{body}");
    }

    async fn binding(&self, route: &'static str) {
        self.binding_of("acme", route).await;
    }

    async fn binding_of(&self, owner: &str, route: &'static str) {
        let (status, body) = self
            .submit(
                route,
                json!({
                    "sender": "cockpit",
                    "owner": { "platform": "github", "host": "github.com", "owner": owner },
                    "policy": { "source": POLICY, "path": ".", "ref": REF },
                    "actor": "5", "actor_name": "Ada"
                }),
            )
            .await;
        assert_eq!(status, 204, "{body}");
    }

    async fn check(&self, repository: &str) {
        let body = attestation_envelope(repository, &["check"], COMMIT, &[], &[]).to_string();
        let address = self.address;
        let (status, body) =
            tokio::task::spawn_blocking(move || post(address, "/v1/attestations", &body))
                .await
                .expect("the request finishes");
        assert_eq!(status, 201, "{body}");
    }

    async fn kept(&self) -> Vec<Row> {
        sqlx::query_as(KEPT)
            .fetch_all(&self.pool)
            .await
            .expect("kept rows")
    }

    async fn assert_kept_under_the_bound_name(&self, step: &str) {
        let others: i64 = sqlx::query_scalar(KEPT_UNDER_ANOTHER_NAME)
            .bind(POLICY)
            .bind(REF)
            .fetch_one(&self.pool)
            .await
            .expect("read the kept names");
        assert_eq!(others, 0, "{step}");
    }

    /// The kept rows equal a fresh evaluation of the current state, and there are `expected`.
    async fn assert_kept_equals_fresh(&self, step: &str, expected: usize) -> Vec<Row> {
        let fresh: Vec<Row> = sqlx::query_as(FRESH)
            .fetch_all(&self.pool)
            .await
            .expect("fresh evaluation");
        let kept = self.kept().await;
        assert_eq!(kept, fresh, "{step}");
        assert_eq!(kept.len(), expected, "{step}");
        self.assert_summaries_equal_fresh(step, &[0, 10, 31, 90])
            .await;
        self.assert_kept_under_the_bound_name(step).await;
        kept
    }

    /// The kept waivers equal those of a fresh evaluation, and there are `expected`.
    async fn assert_waivers_equal_fresh(&self, step: &str, expected: usize) -> Vec<Waiver> {
        let fresh: Vec<Waiver> = sqlx::query_as(FRESH_WAIVERS)
            .fetch_all(&self.pool)
            .await
            .expect("fresh waivers");
        let kept: Vec<Waiver> = sqlx::query_as(KEPT_WAIVERS)
            .fetch_all(&self.pool)
            .await
            .expect("kept waivers");
        assert_eq!(kept, fresh, "{step}");
        assert_eq!(kept.len(), expected, "{step}");
        self.assert_kept_under_the_bound_name(step).await;
        kept
    }

    /// The kept summary that applies at each date equals a fresh evaluation at that date.
    async fn assert_summaries_equal_fresh(&self, step: &str, offsets: &[i64]) -> Vec<Vec<Summary>> {
        let mut summaries = Vec::new();
        for &offset in offsets {
            let date = day(offset);
            let fresh: Vec<Summary> = sqlx::query_as(FRESH_SUMMARY)
                .bind(&date)
                .fetch_all(&self.pool)
                .await
                .expect("fresh summary");
            let kept: Vec<Summary> = sqlx::query_as(KEPT_SUMMARY)
                .bind(&date)
                .fetch_all(&self.pool)
                .await
                .expect("kept summary");
            assert_eq!(
                kept.iter()
                    .map(|r| (&r.0, &r.1, &r.2.0))
                    .collect::<Vec<_>>(),
                fresh
                    .iter()
                    .map(|r| (&r.0, &r.1, &r.2.0))
                    .collect::<Vec<_>>(),
                "{step} at {date}"
            );
            summaries.push(kept);
        }
        summaries
    }

    async fn detail(&self, repository: &str) -> Vec<Value> {
        let body = self
            .read(format!(
                "/v1/repositories/policy?repository=github.com%2F{repository}"
            ))
            .await;
        body["sets"].as_array().expect("sets").clone()
    }

    async fn read(&self, path: String) -> Value {
        let address = self.address;
        let (status, body) =
            tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", "1")]))
                .await
                .expect("the read finishes");
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).expect("a JSON body")
    }
}

struct Repository {
    name: &'static str,
    archived: bool,
    fork: bool,
    properties: Value,
}

fn repository(name: &'static str, tier: &str) -> Repository {
    Repository {
        name,
        archived: false,
        fork: false,
        properties: json!({ "tier": tier }),
    }
}

fn classes() -> Value {
    json!({
        "everyone": { "type": "all" },
        "gold": { "type": "attribute", "name": "tier", "values": ["gold"] },
        "listed": { "type": "repositories", "repositories": ["github.com/acme/fork"] }
    })
}

fn assignment(set: &str, classes: &[&str], stages: &[(String, &str)]) -> Value {
    json!({
        "rule_set": { "source": SETS, "path": "sets", "id": set }, "classes": classes,
        "stages": stages
            .iter()
            .map(|(date, minimum)| json!({ "date": date, "minimum_version": minimum }))
            .collect::<Vec<_>>()
    })
}

fn assignments(minimum: &str) -> Value {
    json!([
        assignment(
            "base",
            &["everyone"],
            &[(day(-30), "1.0"), (day(-1), minimum), (day(30), "3.0")]
        ),
        assignment("gold", &["gold", "listed"], &[(day(-2), "1.0")]),
        assignment("base", &["gold"], &[(day(-5), "1.5")]),
    ])
}

fn repositories() -> Vec<Repository> {
    vec![
        repository("gold", "gold"),
        repository("silver", "silver"),
        Repository {
            fork: true,
            ..repository("fork", "gold")
        },
        Repository {
            archived: true,
            ..repository("archived", "gold")
        },
    ]
}

// @verifies REQ-0110, REQ-0186: the kept requirements equal a fresh evaluation after each trigger, and a deleted repository has none.
#[tokio::test]
async fn the_kept_requirements_equal_a_fresh_evaluation_after_each_trigger() {
    let (mut world, _database) = World::start().await;
    world.sync("acme", &repositories()).await;
    world
        .assert_kept_equals_fresh("a sync without policy", 0)
        .await;

    world.register("1.0", classes(), assignments("2.0")).await;
    world
        .assert_kept_equals_fresh("a registration without binding", 0)
        .await;

    world.binding("/v1/policy-bindings").await;
    // gold: base, gold; silver: base; fork: gold only because it is listed; archived: none.
    let bound = world.assert_kept_equals_fresh("a binding", 9).await;
    assert!(bound.iter().all(|row| !row.2), "there is no evidence yet");

    world.check("github.com/acme/gold").await;
    let attested = world
        .assert_kept_equals_fresh("a check attestation", 9)
        .await;
    assert!(
        attested
            .iter()
            .all(|row| row.2 == (row.0 == "github.com/acme/gold"))
    );

    world.register("1.1", classes(), assignments("2.5")).await;
    let registered = world
        .assert_kept_equals_fresh("a policy registration", 9)
        .await;
    assert!(registered.iter().all(|row| row.5 == "1.1"));
    assert!(registered.iter().any(|row| row.8 == "2.5"));

    let mut changed = repositories();
    changed[1].properties = json!({ "tier": "gold" });
    changed[2].fork = false;
    changed[3].archived = false;
    changed.push(repository("added", "gold"));
    world.sync("acme", &changed).await;
    world
        .assert_kept_equals_fresh("a sync of properties, fork, archived and list", 25)
        .await;

    let completed_at = world.next_sync_time();
    let archived = inventory_entry(
        "gold",
        true,
        &access("all", completed_at, &[user(1, "pull", false)]),
    );
    post_sync(world.address, "acme/gold", completed_at, &[archived], &[]).await;
    world
        .assert_kept_equals_fresh("a sync of one repository that archives it", 20)
        .await;

    let deleted = changed.remove(1);
    world.sync("acme", &changed).await;
    world
        .assert_kept_equals_fresh("a sync that no longer finds a repository", 20)
        .await;
    changed.push(deleted);
    world.sync("acme", &changed).await;
    world
        .assert_kept_equals_fresh("a sync that finds it again", 25)
        .await;

    world.binding("/v1/policy-bindings/remove").await;
    world.assert_kept_equals_fresh("an unbinding", 0).await;
}

// @verifies REQ-0110: a stage turns from announced to in force without a recomputation.
#[tokio::test]
async fn a_stage_in_force_follows_from_the_kept_stages_and_the_date() {
    let (mut world, _database) = World::start().await;
    world.sync("acme", &[repository("gold", "gold")]).await;
    world.register("1.0", classes(), assignments("2.0")).await;
    world.binding("/v1/policy-bindings").await;
    let before = world.kept().await;

    let in_force = |date: &str| {
        let kept = before.clone();
        let date: NaiveDate = date.parse().expect("date");
        kept.iter()
            .filter(|row| row.1 == "base" && row.7 <= date)
            .fold(std::collections::BTreeMap::new(), |mut latest, row| {
                let stage = latest.entry(row.6).or_insert((row.7, row.8.clone()));
                if row.7 > stage.0 {
                    *stage = (row.7, row.8.clone());
                }
                latest
            })
            .into_values()
            .map(|(_, minimum)| minimum)
            .max()
            .expect("a stage in force")
    };
    let today = in_force(&day(0));
    assert_eq!(today, "2.0");
    assert_eq!(
        world.detail("acme/gold").await[0]["minimum"]["version"],
        today
    );
    assert_eq!(in_force(&day(31)), "3.0");
    assert_eq!(world.kept().await, before, "reading recomputes nothing");
    world
        .assert_kept_equals_fresh("the date", before.len())
        .await;
}

// @verifies REQ-0112: the kept summary that applies before and after a stage date equals a fresh evaluation at that date.
#[tokio::test]
async fn the_kept_summary_that_applies_at_a_date_equals_a_fresh_evaluation_at_it() {
    let (mut world, _database) = World::start().await;
    world
        .sync(
            "acme",
            &[repository("gold", "gold"), repository("silver", "silver")],
        )
        .await;
    world
        .register(
            "1.0",
            classes(),
            json!([
                assignment("base", &["everyone"], &[(day(-3), "1.0")]),
                assignment("later", &["gold"], &[(day(30), "1.0")]),
                assignment(
                    "stricter",
                    &["everyone"],
                    &[(day(-3), "1.0"), (day(60), "9.0")]
                )
            ]),
        )
        .await;
    world.binding("/v1/policy-bindings").await;
    world.check("github.com/acme/gold").await;

    let at = world
        .assert_summaries_equal_fresh("a binding and a check", &[-5, 0, 29, 30, 59, 60, 400])
        .await;
    let reasons = |dates: usize, repository: &str| -> usize {
        at[dates]
            .iter()
            .find(|row| row.0.ends_with(repository))
            .map_or(0, |row| row.2.0.as_array().expect("reasons").len())
    };
    assert_eq!(at[0].len(), 0, "nothing is in force before the first stage");
    assert_eq!(reasons(1, "gold"), 2, "base and stricter");
    assert_eq!(reasons(3, "gold"), 3, "later from its date");
    assert_eq!(reasons(3, "silver"), 2);
    let rows: i64 = sqlx::query_scalar("select count(*) from repository_policy_summaries where repository_id = (select repository_id from repository_names where name = 'github.com/acme/gold')")
        .fetch_one(&world.pool)
        .await
        .expect("count");
    assert_eq!(rows, 3, "today, and each later stage date once");

    world.check("github.com/acme/silver").await;
    world
        .assert_summaries_equal_fresh("another check", &[0, 30, 60])
        .await;
    world.binding("/v1/policy-bindings/remove").await;
    let unbound = world
        .assert_summaries_equal_fresh("an unbinding", &[0, 60])
        .await;
    assert!(unbound.iter().all(Vec::is_empty));
}

fn waiver(repository: &str, set: &str, reason: &str, expires: &str) -> Value {
    json!({
        "repository": format!("github.com/acme/{repository}"),
        "rule_set": { "source": SETS, "path": "sets", "id": set },
        "reason": reason, "expires": expires
    })
}

// @verifies REQ-0110, REQ-0112: the kept waivers and the summary at each date, a waiver expiry included, equal a fresh evaluation after each trigger.
#[tokio::test]
async fn the_kept_waivers_and_summaries_equal_a_fresh_evaluation_after_each_trigger() {
    let (mut world, _database) = World::start().await;
    world.sync("acme", &repositories()).await;
    let waivers = json!([
        waiver("gold", "base", "Replaced next quarter.", &day(10)),
        waiver("gold", "gold", "Gold tier ends.", &day(45)),
        waiver("silver", "gold", "Not required of silver.", &day(10)),
        waiver("archived", "base", "Archived anyway.", &day(10)),
        waiver("silver", "base", "Expired already.", &day(-1)),
    ]);
    world
        .register_waiving("1.0", classes(), assignments("2.0"), waivers.clone())
        .await;
    world
        .assert_waivers_equal_fresh("a registration without binding", 0)
        .await;

    world.binding("/v1/policy-bindings").await;
    let bound = world.assert_waivers_equal_fresh("a binding", 3).await;
    assert_eq!(
        bound
            .iter()
            .map(|row| (row.0.as_str(), row.1.as_str()))
            .collect::<Vec<_>>(),
        [
            ("github.com/acme/gold", "base"),
            ("github.com/acme/gold", "gold"),
            ("github.com/acme/silver", "base")
        ],
        "only waivers of a requirement are kept, an expired one too"
    );
    world.check("github.com/acme/gold").await;
    world
        .assert_kept_equals_fresh("a check attestation", 9)
        .await;
    world
        .assert_summaries_equal_fresh("a waiver expiry", &[0, 9, 10, 44, 45, 46])
        .await;
    let gold: Vec<String> = sqlx::query_scalar(
        "select applies_from::text from repository_policy_summaries
         where repository_id = (select repository_id from repository_names where name = 'github.com/acme/gold') order by applies_from",
    )
    .fetch_all(&world.pool)
    .await
    .expect("the timeline");
    assert_eq!(gold, [day(0), day(10), day(30), day(45)]);

    world
        .register_waiving(
            "1.1",
            classes(),
            assignments("2.0"),
            json!([waiver("gold", "base", "Extended.", &day(20))]),
        )
        .await;
    let registered = world
        .assert_waivers_equal_fresh("a registration that drops waivers", 1)
        .await;
    assert_eq!(registered[0].3, "1.1");
    world
        .assert_summaries_equal_fresh("the new version", &[0, 19, 20])
        .await;

    world.binding("/v1/policy-bindings/remove").await;
    world.assert_waivers_equal_fresh("an unbinding", 0).await;
}

// @verifies REQ-0110: a repository identity composed of the longest owner and name a sync accepts, longer than 256 characters, is kept in the requirements and the summaries.
#[tokio::test]
async fn a_long_repository_name_is_kept_in_the_requirements_and_summaries() {
    let (mut world, _database) = World::start().await;
    let owner = "o".repeat(128);
    let name: &'static str = Box::leak("n".repeat(128).into_boxed_str());
    world.sync(&owner, &[repository(name, "gold")]).await;
    world.register("1.0", classes(), assignments("2.0")).await;
    world.binding_of(&owner, "/v1/policy-bindings").await;

    let repository = format!("github.com/{owner}/{name}");
    assert!(repository.len() > 256);
    let kept: (i64, i64) = sqlx::query_as(
        "select (select count(*) from repository_policy_requirements where repository_id = (select repository_id from repository_names where name = $1)),
                (select count(*) from repository_policy_summaries where repository_id = (select repository_id from repository_names where name = $1))",
    )
    .bind(&repository)
    .fetch_one(&world.pool)
    .await
    .expect("read the kept rows");
    assert!(kept.0 > 0 && kept.1 > 0, "{kept:?}");
}

// @verifies REQ-0107, REQ-0108: a rule registration that verifies the PASS result a required Rule
// Set rests on completes the set and updates the policy summary and the outcome history.
#[tokio::test]
async fn a_rule_registration_that_verifies_a_result_updates_the_policy_summary() {
    let (mut world, _database) = World::start().await;
    world.sync("acme", &[repository("app", "silver")]).await;
    world
        .register(
            "1.0",
            classes(),
            json!([assignment("base", &["everyone"], &[(day(-30), "1.0")])]),
        )
        .await;
    world.binding("/v1/policy-bindings").await;
    let registered = json!({"source": "github.com/standards/rules", "path": ".please/checks",
                            "id": "lint", "version": "1.0", "kind": "check"});
    let check = RegisteredCheck::seed(&world.pool, registered, COMMIT).await;
    let (status, body) = world
        .submit(
            "/v1/rule-set-registrations",
            json!({"sender": "ci", "commit": COMMIT, "sets": [{
                "source": SETS, "path": "sets", "id": "base", "version": "1.0", "definition": {},
                "members": [check.member(true)]
            }]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let mut reported = check.rule().clone();
    reported["version"] = json!("1.1");
    let unregistered_pass = check_result(0, "PASS", &reported, &check_digest(&reported));
    let mut evidence = attestation_with_results(
        "github.com/acme/app",
        &["check"],
        COMMIT,
        &[unregistered_pass],
    );
    evidence["attestation"]["rule_sets"] = json!([{"source": SETS, "path": "sets", "id": "base",
                                                   "version": "1.0", "execution_points": ["check"]}]);
    let (status, body) = world.submit("/v1/attestations", evidence).await;
    assert_eq!(status, 201, "{body}");
    let summaries = world
        .assert_summaries_equal_fresh("an unverified PASS", &[0])
        .await;
    assert_eq!(summaries[0][0].1, "failing");
    assert_eq!(
        world.detail("acme%2Fapp").await[0]["non_passing_members"],
        json!([{"source": reported["source"], "path": reported["path"], "id": "lint",
                "version": "1.0", "status": "PASS", "verification": "unregistered"}])
    );

    let mut rule = reported.clone();
    rule["definition"] = json!({});
    rule["files"] = json!({});
    let (status, body) = world
        .submit(
            "/v1/rule-registrations",
            json!({"sender": "ci", "commit": COMMIT, "rules": [rule]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let receipt: Value = serde_json::from_str(&body).expect("a receipt");
    assert_eq!(receipt["outcomes"][0]["digest"], check_digest(&reported));

    let summaries = world
        .assert_summaries_equal_fresh("a verifying registration", &[0])
        .await;
    assert_eq!(summaries[0][0].1, "met");
    assert_eq!(
        world.detail("acme%2Fapp").await[0]["non_passing_members"],
        json!([])
    );
    let history: Vec<String> = sqlx::query_scalar(
        "select outcome from repository_state_intervals
         where repository_id = (select repository_id from repository_names where name = 'github.com/acme/app') and dimension = 'rule_set' and not forecast
         order by valid_from, id",
    )
    .fetch_all(&world.pool)
    .await
    .expect("read the outcome history");
    assert_eq!(history[history.len() - 2..], ["failing", "met"]);
}

// @verifies REQ-0100, REQ-0107, REQ-0110: a check attestation that the gateway received before the
// current one and delivers after it changes neither the status, the completeness nor the policy
// requirements, and the history shows both at their receipt times.
#[tokio::test]
async fn a_late_older_attestation_leaves_the_current_state_as_it_is() {
    let (mut world, _database) = World::start().await;
    world.sync("acme", &[repository("app", "silver")]).await;
    world
        .register(
            "1.0",
            classes(),
            json!([assignment("base", &["everyone"], &[(day(-30), "1.0")])]),
        )
        .await;
    world.binding("/v1/policy-bindings").await;
    let rule = json!({"source": "github.com/standards/rules", "path": ".please/checks",
                      "id": "lint", "version": "1.0", "kind": "check"});
    let check = RegisteredCheck::seed(&world.pool, rule, COMMIT).await;
    let (status, body) = world
        .submit(
            "/v1/rule-set-registrations",
            json!({"sender": "ci", "commit": COMMIT, "sets": [{
                "source": SETS, "path": "sets", "id": "base", "version": "1.0", "definition": {},
                "members": [check.member(true)]
            }]}),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let newer = sync_now() - Duration::minutes(10);
    let older = newer - Duration::minutes(10);
    let deliver = |result: &'static str, received_at: DateTime<Utc>| {
        let mut body = attestation_with_results(
            "github.com/acme/app",
            &["check"],
            COMMIT,
            &[check.result(0, result)],
        );
        body["received_at"] = json!(received_at);
        body["attestation"]["overall"] = json!(result);
        body["attestation"]["rule_sets"] = json!([{"source": SETS, "path": "sets", "id": "base",
                                                   "version": "1.0", "execution_points": ["check"]}]);
        world.submit("/v1/attestations", body)
    };
    let state = async || {
        let overview = world.read("/v1/repositories/overview".to_owned()).await;
        let completeness: Vec<Value> = sqlx::query_scalar(
            "select to_jsonb(c) from repository_current_rule_set_completeness as c",
        )
        .fetch_all(&world.pool)
        .await
        .expect("read the kept completeness");
        let intervals: i64 = sqlx::query_scalar("select count(*) from repository_state_intervals")
            .fetch_one(&world.pool)
            .await
            .expect("count the state intervals");
        (
            overview["repositories"].clone(),
            completeness,
            intervals,
            world.detail("acme%2Fapp").await,
        )
    };

    let (status, body) = deliver("PASS", newer).await;
    assert_eq!(status, 201, "{body}");
    let before = state().await;
    assert_eq!(before.0[0]["latest_check"]["overall"], "PASS", "{before:?}");
    assert_eq!(before.1[0]["complete"], true, "{before:?}");
    let (status, body) = deliver("FAIL", older).await;
    assert_eq!(status, 201, "{body}");

    assert_eq!(state().await, before);
    let summaries = world
        .assert_summaries_equal_fresh("a late older attestation", &[0])
        .await;
    assert_eq!(summaries[0][0].1, "met");
    let history = world.read("/v1/attestations".to_owned()).await;
    let shown: Vec<(&Value, DateTime<Utc>)> = history
        .as_array()
        .expect("an array")
        .iter()
        .map(|summary| {
            let time = summary["received_at"].as_str().expect("a time");
            (&summary["overall"], time.parse().expect("a receipt time"))
        })
        .collect();
    assert_eq!(shown, [(&json!("PASS"), newer), (&json!("FAIL"), older)]);
}
