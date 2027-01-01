mod support {
    pub mod postgres;
}

use chrono::{DateTime, Utc};
use ledger::database;
use ledger::repository_conditions::{Facts, conditions};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;

const SINCE: &str = "2026-12-01T00:00:00Z";
const UNMET_SINCE: &str = "2026-11-01T00:00:00Z";

/// A row of `repository_states` with its codes named: status, verdict, mode, unmet and state.
type StateRow = (String, Option<String>, Option<String>, bool, String);

fn facts(state: &'static str, overall: Option<&'static str>) -> Facts<'static> {
    let time = |text: &str| text.parse::<DateTime<Utc>>().ok();
    Facts {
        state,
        has_head: true,
        overall,
        unmet: false,
        unmet_since: time(UNMET_SINCE),
        since: time(SINCE),
    }
}

fn condition(state: &str, reason: &str, since: &str) -> Value {
    json!({"state": state, "reason": reason, "since": since})
}

// @verifies REQ-0193: each reason with its state and time, their precedence and the three modes.
#[test]
fn the_first_matching_condition_applies_under_each_mode() {
    let in_order = json!({"state": "in_order", "reason": null, "since": null});
    let exempt = json!({"state": "exempt", "reason": "ignored", "since": null});
    let unmet = |facts: Facts<'static>| Facts {
        unmet: true,
        ..facts
    };
    let headless = |facts: Facts<'static>| Facts {
        has_head: false,
        ..facts
    };
    let requirement = condition("to_fix", "requirement", UNMET_SINCE);
    let failed = condition("to_fix", "ci_failed", SINCE);
    let errored = condition("to_fix", "ci_error", SINCE);
    let never = condition("not_checked", "never", SINCE);
    let no_commit = condition("not_checked", "no_commit", SINCE);
    let not_synced = condition("not_checked", "not_synced", SINCE);
    let unchecked = condition("not_checked", "unchecked", SINCE);

    for (name, facts, full, lenient) in [
        (
            "requirement before CI",
            unmet(facts("current", Some("FAIL"))),
            &requirement,
            &requirement,
        ),
        (
            "requirement before never",
            unmet(facts("never_integrated", None)),
            &requirement,
            &requirement,
        ),
        (
            "failed CI",
            facts("current", Some("FAIL")),
            &failed,
            &failed,
        ),
        (
            "failed CI before unknown",
            headless(facts("unknown", Some("FAIL"))),
            &failed,
            &failed,
        ),
        (
            "CI error before overdue",
            facts("overdue", Some("ERROR")),
            &errored,
            &errored,
        ),
        ("never", facts("never_integrated", None), &never, &never),
        (
            "no commit",
            headless(facts("unknown", Some("PASS"))),
            &no_commit,
            &no_commit,
        ),
        (
            "not synced",
            facts("unknown", Some("PASS")),
            &not_synced,
            &not_synced,
        ),
        (
            "overdue",
            facts("overdue", Some("PASS")),
            &unchecked,
            &in_order,
        ),
        (
            "pending",
            facts("pending", Some("PASS")),
            &in_order,
            &in_order,
        ),
        (
            "current",
            facts("current", Some("PASS")),
            &in_order,
            &in_order,
        ),
    ] {
        assert_eq!(
            serde_json::to_value(conditions(facts)).expect("JSON"),
            json!({"full": full, "lenient": lenient, "ignored": exempt}),
            "{name}"
        );
    }
}

// @verifies REQ-0193, REQ-0144: the overview and the compliance report order the states alike.
#[tokio::test]
async fn the_overview_orders_the_states_as_the_compliance_report_does() {
    let postgres = support::postgres::postgres().await;
    let pool = database::connect(&postgres.url).await.expect("connect");
    let rows: Vec<StateRow> = sqlx::query_as(AssertSqlSafe(format!(
        "with {} select s.name, v.name, m.name, r.unmet, r.name
             from repository_states as r
             join state_codes as s on s.code = r.state
             left join verdict_codes as v on v.code = r.verdict
             left join mode_codes as m on m.code = r.monitoring",
        include_str!("../src/repository_day_codes.sql")
    )))
    .fetch_all(&pool)
    .await
    .expect("the states of the reports");
    // Five statuses, three verdicts or none, three modes and with or without an unmet Rule Set.
    assert_eq!(rows.len(), 5 * 4 * 3 * 2);
    for (status, verdict, monitoring, unmet, expected) in rows {
        let actual = serde_json::to_value(conditions(Facts {
            state: &status,
            has_head: true,
            overall: verdict.as_deref(),
            unmet,
            unmet_since: None,
            since: None,
        }))
        .expect("JSON");
        let mode = monitoring.as_deref().unwrap_or("full");
        assert_eq!(
            actual[mode]["state"], expected,
            "{status} {verdict:?} {mode} unmet {unmet}"
        );
    }
}
