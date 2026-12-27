mod support {
    pub mod http_get_as;
    pub mod http_post;
    pub mod http_response;
    pub mod migrated;
    pub mod platform_sync;
    pub mod postgres;
}

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use ledger::config::{OverviewConfig, TimeZone};
use ledger::{backfill, database, http, repository_days};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use std::process::Command;
use support::http_get_as::get_as;
use support::http_post::post;
use support::migrated::{TestDatabase, migrated_pool, migrated_postgres};
use support::platform_sync::{
    access, inventory_entry, post_sync, post_sync_body, sync_body, sync_now, user,
};
use tokio::net::TcpListener;

const REPOSITORY: &str = "github.com/acme/app";
const POLICY: &str = "github.com/governance/policies";
const SETS: &str = "github.com/standards/sets";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const BERLIN: &str = "Europe/Berlin";
const NEW_YORK: &str = "America/New_York";

/// The zones furthest east and furthest west, 26 hours apart: a day that has ended in the first is
/// never over in the second for the first two hours after its end, and the zones never share a day.
const FURTHEST_EAST: &str = "Pacific/Kiritimati";
const FURTHEST_WEST: &str = "Etc/GMT+12";

/// The ledger with the days of one time zone. Several can serve one database, one after another,
/// as when an operator changes the setting.
struct Ledger {
    pool: PgPool,
    address: SocketAddr,
}

impl Ledger {
    async fn start(database: &TestDatabase, time_zone: &str) -> Self {
        let pool = database::connect_in(&database.url, &TimeZone::named(time_zone))
            .await
            .expect("connect");
        Self::over(pool).await
    }

    async fn over(pool: PgPool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(http::run(listener, pool.clone()));
        Self { pool, address }
    }

    async fn status_and_body(&self, path: &str) -> (u16, Value) {
        let (address, path) = (self.address, path.to_owned());
        let (status, body) =
            tokio::task::spawn_blocking(move || get_as(address, &path, &[("X-Viewer-Id", "1")]))
                .await
                .expect("the read finishes");
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    async fn read(&self, path: &str) -> Value {
        let (status, body) = self.status_and_body(path).await;
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    async fn submit(&self, route: &'static str, body: Value) {
        let address = self.address;
        let (status, body) =
            tokio::task::spawn_blocking(move || post(address, route, &body.to_string()))
                .await
                .expect("the write finishes");
        assert!((200..300).contains(&status), "{route}: {status} {body}");
    }

    /// Lists viewer 1 for the repository.
    async fn sync(&self) {
        let completed_at = sync_now() - TimeDelta::minutes(1);
        let entry = inventory_entry(
            "app",
            false,
            &access("all", completed_at, &[user(1, "pull", false)]),
        );
        post_sync(self.address, "acme/*", completed_at, &[entry], &[]).await;
    }

    /// Lists viewer 1 for the repository, and viewer 5 as an administrator who may bind policies.
    async fn sync_with_administrator(&self) {
        let completed_at = sync_now() - TimeDelta::minutes(1);
        let users = [user(1, "pull", false), user(5, "admin", true)];
        let entry = inventory_entry("app", false, &access("all", completed_at, &users));
        let mut body = sync_body("acme/*", completed_at, &[entry], &[]);
        body["owner_administrators"] =
            json!({ "coverage": "known", "read_at": completed_at, "users": [5] });
        let (status, receipt) = post_sync_body(self.address, &body).await;
        assert_eq!(status, 204, "{receipt}");
    }

    async fn today(&self) -> NaiveDate {
        sqlx::query_scalar("select current_date")
            .fetch_one(&self.pool)
            .await
            .expect("read the day")
    }

    async fn close(&self, now: &str) {
        self.close_at(now.parse().expect("an instant")).await;
    }

    async fn close_at(&self, now: DateTime<Utc>) {
        assert!(
            repository_days::close_at(&self.pool, now)
                .await
                .expect("close")
        );
    }

    async fn backfill(&self) {
        assert!(
            backfill::run_pending(&self.pool, &OverviewConfig::default())
                .await
                .expect("backfill")
        );
    }

    async fn status(&self, outcome: &str, from: &str) {
        self.interval(None, outcome, from.parse().expect("an instant"))
            .await;
    }

    async fn interval(&self, rule_set: Option<&str>, outcome: &str, from: DateTime<Utc>) {
        sqlx::query(
            "insert into repository_state_intervals
                 (repository_id, dimension, rule_set_source, rule_set_path, rule_set_id, outcome,
                  valid_from, forecast)
             values (identify_repository($1), case when $2::text is null then 'status' else 'rule_set' end,
                     case when $2::text is not null then $3 end,
                     case when $2::text is not null then 'sets' end, $2, $4, $5, false)",
        )
        .bind(REPOSITORY)
        .bind(rule_set)
        .bind(SETS)
        .bind(outcome)
        .bind(from)
        .execute(&self.pool)
        .await
        .expect("record the interval");
    }

    async fn forget_intervals(&self) {
        sqlx::query("delete from repository_state_intervals")
            .execute(&self.pool)
            .await
            .expect("forget the intervals of the sync");
    }

    async fn compliance(&self, first: &str, last: &str) -> Vec<(String, Value)> {
        let report = self
            .read(&format!(
                "/v1/reports/compliance?all=true&from={first}&to={last}"
            ))
            .await;
        report["days"]
            .as_array()
            .expect("days")
            .iter()
            .map(|day| {
                let date = day["date"].as_str().expect("a date").to_owned();
                (
                    date,
                    json!([
                        day["verdicts"]["pass"],
                        day["verdicts"]["fail"],
                        day["outcomes"]["met"],
                        day["outcomes"]["failing"]
                    ]),
                )
            })
            .collect()
    }

    /// The compliance report from the intervals, as before the kept days are complete.
    async fn compliance_of_intervals(&self, first: &str, last: &str) -> Vec<(String, Value)> {
        self.complete_days(false).await;
        let days = self.compliance(first, last).await;
        self.complete_days(true).await;
        days
    }

    async fn complete_days(&self, complete: bool) {
        sqlx::query(
            "update backfills set completed_at = case when $1 then now() end
             where name = 'repository-days'",
        )
        .bind(complete)
        .execute(&self.pool)
        .await
        .expect("record the backfill of the kept days");
    }

    async fn kept(&self) -> Vec<(NaiveDate, Option<i16>, i16)> {
        sqlx::query_as("select day, verdict, seen from repository_days order by day")
            .fetch_all(&self.pool)
            .await
            .expect("read the kept days")
    }
}

fn day(day: &str) -> NaiveDate {
    day.parse().expect("a day")
}

fn failing_from(days: &[(String, Value)]) -> Option<&str> {
    days.iter()
        .find(|(_, counts)| counts[1] == 1)
        .map(|(day, _)| day.as_str())
}

async fn release(ledger: &Ledger, version: &str, received_at: &str) {
    sqlx::query(
        "insert into release_facts
             (repository, version, commit_sha, sender, auth_method, received_at, repository_id)
         values ($1, $2, $3, 'ci', 'api_key', $4::text::timestamptz, identify_repository($1))",
    )
    .bind(REPOSITORY)
    .bind(version)
    .bind(COMMIT)
    .bind(received_at)
    .execute(&ledger.pool)
    .await
    .expect("record the release");
}

async fn released_on(ledger: &Ledger, day: &str) -> Vec<Value> {
    let report = ledger
        .read(&format!(
            "/v1/reports/releases?all=true&from={day}&to={day}"
        ))
        .await;
    report["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|release| json!([release["version"], release["received_at"]]))
        .collect()
}

// @verifies REQ-0176, REQ-0079: the zone of the setting is told to every reader and is UTC without one.
#[tokio::test(flavor = "multi_thread")]
async fn the_viewer_access_read_states_the_time_zone() {
    let database = migrated_postgres().await;

    for (ledger, zone) in [
        (Ledger::over(migrated_pool(&database).await).await, "UTC"),
        (Ledger::start(&database, BERLIN).await, BERLIN),
    ] {
        assert_eq!(
            ledger.read("/v1/viewer/access").await,
            json!({ "eligible": false, "time_zone": zone })
        );
    }
}

// @verifies REQ-0176: an event at 23:30 UTC belongs to the next day in Berlin and to the same day
// in UTC and in New York, and its instant stays in UTC.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_late_in_the_utc_day_belongs_to_the_next_day_in_berlin() {
    let database = migrated_postgres().await;
    let utc = Ledger::start(&database, "UTC").await;
    utc.sync().await;
    release(&utc, "1.0", "2026-11-10T23:30:00Z").await;
    release(&utc, "2.0", "2026-11-11T03:30:00Z").await;
    let berlin = Ledger::start(&database, BERLIN).await;
    let new_york = Ledger::start(&database, NEW_YORK).await;
    let first = json!(["1.0", "2026-11-10T23:30:00.000000Z"]);
    let second = json!(["2.0", "2026-11-11T03:30:00.000000Z"]);

    for (ledger, on_the_tenth, on_the_eleventh) in [
        (&utc, vec![first.clone()], vec![second.clone()]),
        (&berlin, vec![], vec![second.clone(), first.clone()]),
        (&new_york, vec![second.clone(), first.clone()], vec![]),
    ] {
        assert_eq!(released_on(ledger, "2026-11-10").await, on_the_tenth);
        assert_eq!(released_on(ledger, "2026-11-11").await, on_the_eleventh);
    }
}

// @verifies REQ-0176: the first recorded day and the verdict of a release are those of its local day.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_recorded_day_and_the_days_of_the_series_are_local() {
    let database = migrated_postgres().await;
    let berlin = Ledger::start(&database, BERLIN).await;
    berlin.sync().await;
    sqlx::query(
        "insert into commit_summaries (repository_id, commit_sha, first_push_at)
         values (identify_repository($1), $2, '2026-11-10 23:30Z')",
    )
    .bind(REPOSITORY)
    .bind(COMMIT)
    .execute(&berlin.pool)
    .await
    .expect("record the push");

    let report = berlin
        .read("/v1/reports/hook-friction?all=true&from=2026-11-10&to=2026-11-11")
        .await;

    assert_eq!(report["recorded_since"], "2026-11-11");
    assert_eq!(report["days"][0]["commits"], 0);
    assert_eq!(report["days"][1]["commits"], 1);
}

// @verifies REQ-0176, REQ-0130: today in the zone is the last day a period may end on.
#[tokio::test(flavor = "multi_thread")]
async fn a_period_ends_no_later_than_today_in_the_zone() {
    let database = migrated_postgres().await;
    for zone in [FURTHEST_EAST, FURTHEST_WEST] {
        let ledger = Ledger::start(&database, zone).await;
        let today = ledger.today().await;
        let tomorrow = today + TimeDelta::days(1);

        for path in [
            "/v1/reports/compliance?all=true&from=2026-11-10&to=",
            "/v1/attestations/count?from=2026-11-10&to=",
            "/v1/reports/point-in-time?repository=github.com/acme/app&date=",
        ] {
            let accepted = ledger.status_and_body(&format!("{path}{today}")).await.0;
            let rejected = ledger.status_and_body(&format!("{path}{tomorrow}")).await.0;
            assert_eq!((accepted, rejected), (200, 400), "{zone}: {path}");
        }
        let verdict = ledger
            .read(&format!(
                "/v1/repositories/commit-verdict?repository={REPOSITORY}&commit={COMMIT}"
            ))
            .await;
        assert_eq!(verdict["day"], today.to_string());
    }
}

fn policy(stages: &Value, waivers: &Value) -> Value {
    json!({
        "sender": POLICY, "ref": "refs/heads/main",
        "policies": [{
            "source": POLICY, "path": ".", "version": "1.0", "commit": COMMIT,
            "document": {
                "kind": "please-behave/policy", "format": 2, "version": "1.0",
                "classes": { "everyone": { "type": "all" } },
                "assignments": [{
                    "rule_set": { "source": SETS, "path": "sets", "id": "base" },
                    "classes": ["everyone"], "stages": stages
                }],
                "waivers": waivers
            }
        }]
    })
}

/// A repository checked without the Rule Set that the bound policy requires.
async fn require(ledger: &Ledger, stages: &Value, waivers: &Value) {
    ledger.sync_with_administrator().await;
    ledger
        .submit(
            "/v1/attestations",
            json!({
                "sender": "ci",
                "attestation": {
                    "schema_version": 1, "repository": REPOSITORY, "commit": COMMIT,
                    "execution_points": ["check"], "overall": "PASS", "results": []
                }
            }),
        )
        .await;
    ledger
        .submit("/v1/policy-registrations", policy(stages, waivers))
        .await;
    ledger
        .submit(
            "/v1/policy-bindings",
            json!({
                "sender": "cockpit",
                "owner": { "platform": "github", "host": "github.com", "owner": "acme" },
                "policy": { "source": POLICY, "path": ".", "ref": "refs/heads/main" },
                "actor": "5", "actor_name": "Ada"
            }),
        )
        .await;
}

async fn forecasts(ledger: &Ledger) -> Vec<(String, DateTime<Utc>)> {
    sqlx::query_as(
        "select outcome, valid_from from repository_state_intervals
         where dimension = 'rule_set' and forecast order by valid_from",
    )
    .fetch_all(&ledger.pool)
    .await
    .expect("read the forecasts")
}

fn forecast(outcome: &str, from: &str) -> (String, DateTime<Utc>) {
    (outcome.to_owned(), from.parse().expect("an instant"))
}

// @verifies REQ-0176, REQ-0121: a stage and a waiver take effect at local midnight, in summer and
// in winter, and a changed zone moves what has not happened yet, also back to UTC.
#[tokio::test(flavor = "multi_thread")]
async fn a_stage_and_a_waiver_take_effect_at_local_midnight() {
    let database = migrated_postgres().await;
    let berlin = Ledger::start(&database, BERLIN).await;
    require(
        &berlin,
        &json!([{ "date": "2036-07-01", "minimum_version": "1.0" }]),
        &json!([{
            "repository": REPOSITORY,
            "rule_set": { "source": SETS, "path": "sets", "id": "base" },
            "reason": "Replaced soon.", "expires": "2037-01-01"
        }]),
    )
    .await;
    let in_berlin = [
        forecast("waived", "2036-06-30T22:00:00Z"),
        forecast("missing", "2036-12-31T23:00:00Z"),
    ];
    assert_eq!(forecasts(&berlin).await, in_berlin);
    berlin.close_at(Utc::now()).await;
    berlin.backfill().await;
    assert_eq!(forecasts(&berlin).await, in_berlin);

    let new_york = Ledger::start(&database, NEW_YORK).await;
    new_york.backfill().await;
    assert_eq!(
        forecasts(&new_york).await,
        [
            forecast("waived", "2036-07-01T04:00:00Z"),
            forecast("missing", "2037-01-01T05:00:00Z"),
        ]
    );

    let utc = Ledger::start(&database, "UTC").await;
    utc.backfill().await;
    assert_eq!(
        forecasts(&utc).await,
        [
            forecast("waived", "2036-07-01T00:00:00Z"),
            forecast("missing", "2037-01-01T00:00:00Z"),
        ]
    );
}

// @verifies REQ-0176, REQ-0108: a stage dated today is in force, and one dated tomorrow is not, by
// the day of the zone, where the furthest zones never agree on the day.
#[tokio::test(flavor = "multi_thread")]
async fn a_stage_is_in_force_from_its_day_in_the_zone() {
    for (zone, in_force) in [(FURTHEST_EAST, true), (FURTHEST_WEST, false)] {
        let database = migrated_postgres().await;
        let east = Ledger::start(&database, FURTHEST_EAST).await;
        let ledger = Ledger::start(&database, zone).await;
        let stage = east.today().await.to_string();
        require(
            &ledger,
            &json!([{ "date": stage, "minimum_version": "1.0" }]),
            &json!([]),
        )
        .await;

        let read = ledger
            .read(&format!("/v1/repositories/policy?repository={REPOSITORY}"))
            .await;

        assert_eq!(read["sets"][0]["minimum"].is_object(), in_force, "{zone}");
        assert_eq!(forecasts(&ledger).await.is_empty(), in_force, "{zone}");
    }
}

// @verifies REQ-0176, REQ-0143, REQ-0131: the day of 25 hours and the day of 23 hours end at local
// midnight, are closed 15 minutes later, and read the same from the kept days and the intervals.
#[tokio::test(flavor = "multi_thread")]
async fn a_day_of_twenty_three_or_twenty_five_hours_ends_at_local_midnight() {
    for (long_or_short, before_midnight, after_midnight, too_early, closing, next) in [
        (
            "2026-10-25",
            "2026-10-25T22:30:00Z",
            "2026-10-25T23:30:00Z",
            "2026-10-25T23:14:59Z",
            "2026-10-25T23:15:00Z",
            "2026-10-26",
        ),
        (
            "2026-03-29",
            "2026-03-29T21:30:00Z",
            "2026-03-29T22:30:00Z",
            "2026-03-29T22:14:59Z",
            "2026-03-29T22:15:00Z",
            "2026-03-30",
        ),
    ] {
        let database = migrated_postgres().await;
        let berlin = Ledger::start(&database, BERLIN).await;
        berlin.sync().await;
        berlin.forget_intervals().await;
        berlin.status("current:PASS", "2026-03-01T12:00:00Z").await;
        berlin.status("current:FAIL", before_midnight).await;
        berlin.status("current:PASS", after_midnight).await;

        berlin.close(too_early).await;
        assert!(
            berlin
                .kept()
                .await
                .iter()
                .all(|row| row.0 < day(long_or_short))
        );
        berlin.close(closing).await;
        assert_eq!(
            berlin.kept().await.last().map(|row| (row.0, row.1)),
            Some((day(long_or_short), Some(1)))
        );
        berlin.backfill().await;

        let kept = berlin.compliance(long_or_short, next).await;
        assert_eq!(
            kept,
            berlin.compliance_of_intervals(long_or_short, next).await
        );
        assert_eq!(kept[0].1, json!([0, 1, 0, 0]), "{long_or_short}");
        assert_eq!(kept[1].1, json!([1, 0, 0, 0]), "{next}");
    }
}

// @verifies REQ-0176: a day starts at its first instant where midnight occurs twice (the Azores in
// October) and where it does not exist (Chile in September), and no day is left out.
#[tokio::test(flavor = "multi_thread")]
async fn a_day_starts_at_its_first_instant_when_the_clock_changes_at_midnight() {
    let database = migrated_postgres().await;
    let azores = Ledger::start(&database, "Atlantic/Azores").await;
    azores.sync().await;
    release(&azores, "1.0", "2026-10-25T00:30:00Z").await;
    assert_eq!(
        released_on(&azores, "2026-10-24").await,
        Vec::<Value>::new()
    );
    assert_eq!(released_on(&azores, "2026-10-25").await.len(), 1);

    azores.forget_intervals().await;
    let chile = Ledger::start(&database, "America/Santiago").await;
    chile.status("current:PASS", "2026-09-01T12:00:00Z").await;
    chile.status("current:FAIL", "2026-09-06T04:00:00Z").await;
    chile.close("2026-09-05T12:00:00Z").await;
    chile.backfill().await;
    let open = chile.compliance("2026-09-04", "2026-09-08").await;
    assert_eq!(failing_from(&open), Some("2026-09-06"));
    assert_eq!(
        open,
        chile
            .compliance_of_intervals("2026-09-04", "2026-09-08")
            .await
    );

    chile.close("2026-09-09T12:00:00Z").await;

    assert_eq!(chile.compliance("2026-09-04", "2026-09-08").await, open);
    assert_eq!(chile.kept().await.len(), 8, "a row for each day");
}

/// Closes 10 November in one zone and then changes to another, with a failure that began and one
/// Rule Set outcome that changed between the end of that day in both zones.
async fn change_zone(from: &str, to: &str, between: &str) -> (TestDatabase, Ledger) {
    let database = migrated_postgres().await;
    let before = Ledger::start(&database, from).await;
    before.sync().await;
    before.forget_intervals().await;
    let start = "2026-11-08T12:00:00Z".parse().expect("an instant");
    before.interval(None, "current:PASS", start).await;
    before.interval(Some("base"), "met", start).await;
    let between: DateTime<Utc> = between.parse().expect("an instant");
    before.interval(None, "current:FAIL", between).await;
    before.interval(Some("base"), "failing", between).await;
    let back = between + TimeDelta::minutes(20);
    before.interval(Some("base"), "met", back).await;
    before.close("2026-11-11T01:00:00Z").await;
    before.backfill().await;
    let after = Ledger::start(&database, to).await;
    (database, after)
}

// @verifies REQ-0176, REQ-0143, REQ-0131: after the change to a zone further east the kept days stay
// as they are, and what they already hold is not counted again on the days after them.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_to_a_zone_further_east_counts_nothing_twice() {
    let (_database, berlin) = change_zone("UTC", BERLIN, "2026-11-10T23:20:00Z").await;
    let kept = berlin.kept().await;
    assert_eq!(kept.last(), Some(&(day("2026-11-10"), Some(1), 1)));

    let open = berlin.compliance("2026-11-10", "2026-11-12").await;
    berlin.close("2026-11-13T12:00:00Z").await;
    let closed = berlin.compliance("2026-11-10", "2026-11-12").await;

    let after = json!([0, 1, 1, 0]);
    let expected: Vec<(String, Value)> = ["2026-11-10", "2026-11-11", "2026-11-12"]
        .into_iter()
        .map(|day| (day.to_owned(), after.clone()))
        .collect();
    assert_eq!(open, expected);
    assert_eq!(closed, expected);
    let rows = berlin.kept().await;
    assert_eq!(rows[..kept.len()], kept, "kept rows are never rewritten");
    assert_eq!(
        rows[kept.len()..],
        [
            (day("2026-11-11"), Some(1), 1),
            (day("2026-11-12"), Some(1), 0),
        ]
    );
}

// @verifies REQ-0176, REQ-0143, REQ-0131: after the change to a zone further west the kept days stay
// as they are, and what happened after the last of them ended counts on the next day.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_to_a_zone_further_west_loses_nothing() {
    let (_database, new_york) = change_zone("UTC", NEW_YORK, "2026-11-11T02:00:00Z").await;
    let kept = new_york.kept().await;
    assert_eq!(kept.last(), Some(&(day("2026-11-10"), Some(0), 0)));

    let open = new_york.compliance("2026-11-10", "2026-11-12").await;
    new_york.close("2026-11-13T12:00:00Z").await;
    let closed = new_york.compliance("2026-11-10", "2026-11-12").await;

    let expected = [
        ("2026-11-10".to_owned(), json!([1, 0, 1, 0])),
        ("2026-11-11".to_owned(), json!([0, 1, 1, 0])),
        ("2026-11-12".to_owned(), json!([0, 1, 1, 0])),
    ];
    assert_eq!(open, expected);
    assert_eq!(closed, expected);
    let rows = new_york.kept().await;
    assert_eq!(rows[..kept.len()], kept, "kept rows are never rewritten");
    assert_eq!(
        rows[kept.len()..],
        [
            (day("2026-11-11"), Some(1), 1),
            (day("2026-11-12"), Some(1), 0),
        ],
        "the failure that lasted 20 minutes between the days is seen on the next one"
    );
}

// @verifies REQ-0176, REQ-0143: a closed day that is not over yet in the present zone is read from
// the state until now, and is not closed again.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_day_that_is_not_over_in_the_new_zone_follows_the_present_state() {
    let database = migrated_postgres().await;
    let east = Ledger::start(&database, FURTHEST_EAST).await;
    east.sync().await;
    east.forget_intervals().await;
    let now = Utc::now();
    east.interval(None, "current:PASS", now - TimeDelta::days(5))
        .await;
    east.close_at(now).await;
    east.backfill().await;
    let kept = east.kept().await;

    let west = Ledger::start(&database, FURTHEST_WEST).await;
    let today = west.today().await;
    assert!(kept.last().is_some_and(|row| row.0 >= today));
    west.interval(None, "current:FAIL", now - TimeDelta::seconds(1))
        .await;
    west.close_at(now).await;
    west.backfill().await;

    let days = west
        .compliance(
            &(today - TimeDelta::days(1)).to_string(),
            &today.to_string(),
        )
        .await;
    assert_eq!(days[0].1, json!([1, 0, 0, 0]));
    assert_eq!(days[1].1, json!([0, 1, 0, 0]));
    assert_eq!(west.kept().await, kept);
}

async fn fail_lint(ledger: &Ledger) {
    ledger
        .submit(
            "/v1/attestations",
            json!({
                "sender": "dev",
                "attestation": {
                    "schema_version": 1, "repository": REPOSITORY, "commit": COMMIT,
                    "execution_points": ["check"], "overall": "FAIL",
                    "results": [{ "id": "lint", "kind": "check", "status": "FAIL" }]
                }
            }),
        )
        .await;
}

// @verifies REQ-0176, REQ-0125, REQ-0126: results counted before and after a change of the zone each
// count once, on the day of the zone at their receipt, also after another backfill, and a failure
// of a day kept in the zone before still names its attestation.
#[tokio::test(flavor = "multi_thread")]
async fn the_daily_rule_results_count_each_result_once_across_a_change() {
    for (from, to) in [
        (FURTHEST_EAST, FURTHEST_WEST),
        (FURTHEST_WEST, FURTHEST_EAST),
    ] {
        let database = migrated_postgres().await;
        let before = Ledger::start(&database, from).await;
        before.sync().await;
        fail_lint(&before).await;
        let after = Ledger::start(&database, to).await;
        fail_lint(&after).await;
        after.close_at(Utc::now()).await;
        after.backfill().await;
        sqlx::query("delete from backfills where name = 'rule-result-aggregates'")
            .execute(&after.pool)
            .await
            .expect("forget the backfill");
        after.backfill().await;

        let counted: Vec<(NaiveDate, i64)> =
            sqlx::query_as("select day, runs from rule_result_days order by day")
                .fetch_all(&after.pool)
                .await
                .expect("read the days");

        let mut expected = [(before.today().await, 1), (after.today().await, 1)];
        expected.sort_unstable();
        assert_eq!(counted, expected, "{from} to {to}");
        for ledger in [&before, &after] {
            let today = ledger.today().await;
            if today > after.today().await {
                continue;
            }
            let failures = after
                .read(&format!(
                    "/v1/rules/failures?rule_source=&rule_path=&rule_id=lint&from={today}&to={today}"
                ))
                .await;
            let entry = &failures["entries"][0];
            assert_eq!(entry["failures"], 1, "{failures}");
            assert!(entry["last_failure_at"].is_string(), "{failures}");
            assert!(entry["failed_attestation"].is_string(), "{failures}");
        }
    }
}

// @verifies REQ-0176: a name PostgreSQL does not list as a time zone stops the ledger at start with
// a message that names the setting, also one that PostgreSQL would accept as an offset.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_time_zone_stops_the_start() {
    let database = migrated_postgres().await;
    for name in ["Europe/Atlantis", "Berlin-3", "+02:00"] {
        let url = database.url.clone();
        let output = tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_ledger"))
                .env("LEDGER_DATABASE_URL", url)
                .env("LEDGER_BIND_ADDR", "127.0.0.1:0")
                .env("LEDGER_TIME_ZONE", name)
                .env_remove("LEDGER_LOG")
                .output()
                .expect("run the ledger")
        })
        .await
        .expect("the ledger stops");

        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        let failure: Value = stderr
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|line| line["message"] == "the ledger failed")
            .expect("the logged failure");
        assert_eq!(
            failure["error"],
            format!(
                "LEDGER_TIME_ZONE must be an IANA time zone name such as Europe/Berlin, and \
                 {name:?} is not one"
            )
        );
    }
}
