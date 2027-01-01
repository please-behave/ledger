//! The state that a repository has today under each monitoring mode, and why (REQ-0193). The order
//! of the states is the one of `repository_day_codes.sql`, which the reports use.

use chrono::{DateTime, Utc};
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Full,
    Lenient,
    Ignored,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConditionState {
    InOrder,
    ToFix,
    NotChecked,
    Exempt,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Ignored,
    Requirement,
    CiFailed,
    CiError,
    Never,
    NoCommit,
    NotSynced,
    Unchecked,
}

#[derive(Serialize)]
struct Condition {
    state: ConditionState,
    reason: Option<Reason>,
    since: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct Conditions {
    full: Condition,
    lenient: Condition,
    ignored: Condition,
}

/// What the overview entry of a present repository states about it.
#[derive(Clone, Copy)]
pub struct Facts<'a> {
    /// The state on the status ladder.
    pub state: &'a str,
    pub has_head: bool,
    /// The verdict of the latest check.
    pub overall: Option<&'a str>,
    /// Whether a required Rule Set is missing, outdated or failing.
    pub unmet: bool,
    pub unmet_since: Option<DateTime<Utc>>,
    /// Since when the status holds.
    pub since: Option<DateTime<Utc>>,
}

#[must_use]
pub fn conditions(facts: Facts<'_>) -> Conditions {
    Conditions {
        full: condition(facts, Mode::Full),
        lenient: condition(facts, Mode::Lenient),
        ignored: condition(facts, Mode::Ignored),
    }
}

fn condition(facts: Facts<'_>, mode: Mode) -> Condition {
    use ConditionState::{Exempt, InOrder, NotChecked, ToFix};

    let (state, reason, since) = match (facts.state, facts.overall) {
        _ if mode == Mode::Ignored => (Exempt, Some(Reason::Ignored), None),
        _ if facts.unmet => (ToFix, Some(Reason::Requirement), facts.unmet_since),
        (_, Some("FAIL")) => (ToFix, Some(Reason::CiFailed), facts.since),
        (_, Some("ERROR")) => (ToFix, Some(Reason::CiError), facts.since),
        ("never_integrated", _) => (NotChecked, Some(Reason::Never), facts.since),
        ("unknown", _) if !facts.has_head => (NotChecked, Some(Reason::NoCommit), facts.since),
        ("unknown", _) => (NotChecked, Some(Reason::NotSynced), facts.since),
        ("overdue", _) if mode == Mode::Full => (NotChecked, Some(Reason::Unchecked), facts.since),
        _ => (InOrder, None, None),
    };
    Condition {
        state,
        reason,
        since,
    }
}
