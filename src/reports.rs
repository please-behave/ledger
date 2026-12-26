use crate::database;
use crate::repository_days::{self, Closed};
use crate::repository_selection::{SelectionFilters, repository_selection_sql};
use crate::viewer_access::{Visibility, pushable_repositories_sql, visible_repositories_sql};
use chrono::NaiveDate;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, Row, postgres::PgArguments, query::Query, types::Json};
use std::collections::BTreeMap;

// Each report over a period is the CTE `visible` of the viewer, the CTE `filtered` of the visible
// repositories that the class and property filters of a selection select, `report_scope.sql`,
// which selects the visible repositories of the scope, for the reports over state intervals and
// monitoring events `report_series.sql`, which reads the part of their series that the period
// needs, and the statement of the report. The parameters are the viewer ($1, $2), the scope ($3
// to $6, $9 and the filters $10 to $15), the first and last day ($7, $8), whether repositories
// archived today count ($16) and from $17 on those of the report.

/// The longest period of a report, in days.
pub(crate) const MAX_PERIOD_DAYS: i64 = 400;

/// The repositories a report sums over.
pub(crate) enum Scope {
    /// The visible repository that a name leads to.
    Repository(String),
    Policy {
        source: String,
        path: String,
        reference: String,
    },
    RuleSet {
        source: String,
        path: String,
        id: String,
    },
    /// The visible repositories that every given filter selects; without filters, every visible
    /// repository.
    Selection {
        organization: Option<Organization>,
        mine: bool,
        filters: SelectionFilters,
    },
}

/// The repositories of one owner of a code host.
pub(crate) struct Organization {
    pub platform: String,
    pub host: String,
    pub owner: String,
}

impl Scope {
    /// Whether the scope is a set of repositories, as opposed to a policy or a Rule Set, which
    /// count only some Rule Sets of their repositories.
    pub(crate) fn names_repositories(&self) -> bool {
        matches!(self, Self::Repository(_) | Self::Selection { .. })
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Repository(_) => "repository",
            Self::Policy { .. } => "policy",
            Self::RuleSet { .. } => "rule_set",
            Self::Selection { .. } => "selection",
        }
    }

    fn parts(&self) -> [Option<&str>; 3] {
        match self {
            Self::Repository(repository) => [Some(repository), Some(""), Some("")],
            Self::Policy {
                source,
                path,
                reference,
            } => [Some(source), Some(path), Some(reference)],
            Self::RuleSet { source, path, id } => [Some(source), Some(path), Some(id)],
            Self::Selection {
                organization: Some(organization),
                ..
            } => [
                Some(&organization.platform),
                Some(&organization.host),
                Some(&organization.owner),
            ],
            Self::Selection {
                organization: None, ..
            } => [None; 3],
        }
    }

    fn mine(&self) -> bool {
        matches!(self, Self::Selection { mine: true, .. })
    }

    fn filters(&self) -> [Option<&str>; 6] {
        match self {
            Self::Selection { filters, .. } => filters.parameters(),
            _ => [None; 6],
        }
    }
}

/// A period of whole days, from the first to the last one, and whether the repositories that
/// are archived today count in it, as on the repository overview.
pub(crate) struct Period {
    pub first: NaiveDate,
    pub last: NaiveDate,
    pub include_archived: bool,
}

macro_rules! report_statement {
    ($($part:literal),+) => {
        concat!(
            "with visible as (",
            visible_repositories_sql!("$1", "$2"),
            "), filtered as (
                 select repository_id from visible
                 where $3 = 'selection' and ",
            repository_selection_sql!("visible", "repository_id", "$10", "$11", "$12", "$13", "$14", "$15"),
            "), pushable as (
                 select repository_id from (",
            pushable_repositories_sql!("$1", "$2"),
            ") as own where $3 = 'selection' and $9::boolean
             ), ",
            include_str!("report_scope.sql"),
            $(", ", include_str!($part)),+
        )
    };
}

fn bind_report<'q>(
    statement: &'static str,
    visible: Visibility,
    scope: &'q Scope,
    period: &Period,
) -> Query<'q, sqlx::Postgres, PgArguments> {
    let [first, second, third] = scope.parts();
    let filters = scope.filters();
    let query = sqlx::query(statement)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .bind(scope.kind())
        .bind(first)
        .bind(second)
        .bind(third)
        .bind(period.first)
        .bind(period.last)
        .bind(scope.mine());
    filters
        .into_iter()
        .fold(query, Query::bind)
        .bind(period.include_archived)
}

#[derive(FromRow)]
struct CountChange {
    platform: String,
    host: String,
    owner: String,
    dimension: String,
    outcome: String,
    day: NaiveDate,
    change: i64,
}

#[derive(Clone, Default, Serialize)]
struct Statuses {
    never_integrated: i64,
    unknown: i64,
    current: i64,
    pending: i64,
    overdue: i64,
}

#[derive(Clone, Default, Serialize)]
struct Verdicts {
    pass: i64,
    fail: i64,
    error: i64,
}

#[derive(Clone, Default, Serialize)]
struct Outcomes {
    met: i64,
    failing: i64,
    outdated: i64,
    missing: i64,
    no_evidence: i64,
    waived: i64,
}

#[derive(Clone, Default, Serialize)]
struct Monitoring {
    lenient: i64,
    ignored: i64,
}

#[derive(Clone, Default, Serialize)]
struct States {
    in_order: i64,
    to_fix: i64,
    not_checked: i64,
    exempt: i64,
}

#[derive(Clone, Serialize)]
struct Day {
    date: NaiveDate,
    without_history: i64,
    statuses: Statuses,
    verdicts: Verdicts,
    outcomes: Outcomes,
    monitoring: Monitoring,
    #[serde(skip_serializing_if = "Option::is_none")]
    states: Option<States>,
}

impl Day {
    /// A day without counts, with the states of the repositories when `states`.
    fn new(date: NaiveDate, states: bool) -> Self {
        Self {
            date,
            without_history: 0,
            statuses: Statuses::default(),
            verdicts: Verdicts::default(),
            outcomes: Outcomes::default(),
            monitoring: Monitoring::default(),
            states: states.then(States::default),
        }
    }

    /// Adds the count of one series: a recorded status, a Rule Set outcome, a monitoring mode or a
    /// state of the repositories.
    fn add(&mut self, dimension: &str, outcome: &str, count: i64) {
        match dimension {
            "status" => {
                let (state, verdict) = outcome.split_once(':').unwrap_or((outcome, ""));
                let state = match state {
                    "never_integrated" => &mut self.statuses.never_integrated,
                    "unknown" => &mut self.statuses.unknown,
                    "current" => &mut self.statuses.current,
                    "pending" => &mut self.statuses.pending,
                    "overdue" => &mut self.statuses.overdue,
                    _ => return,
                };
                *state += count;
                match verdict {
                    "PASS" => self.verdicts.pass += count,
                    "FAIL" => self.verdicts.fail += count,
                    "ERROR" => self.verdicts.error += count,
                    _ => {}
                }
            }
            "rule_set" => {
                let outcome = match outcome {
                    "met" => &mut self.outcomes.met,
                    "failing" => &mut self.outcomes.failing,
                    "outdated" => &mut self.outcomes.outdated,
                    "missing" => &mut self.outcomes.missing,
                    "no_evidence" => &mut self.outcomes.no_evidence,
                    "waived" => &mut self.outcomes.waived,
                    _ => return,
                };
                *outcome += count;
            }
            "state" => {
                if let Some(states) = &mut self.states {
                    match outcome {
                        "in_order" => states.in_order += count,
                        "to_fix" => states.to_fix += count,
                        "not_checked" => states.not_checked += count,
                        "exempt" => states.exempt += count,
                        _ => {}
                    }
                }
            }
            _ => match outcome {
                "lenient" => self.monitoring.lenient += count,
                "ignored" => self.monitoring.ignored += count,
                _ => {}
            },
        }
    }

    fn with_history(&self) -> i64 {
        let s = &self.statuses;
        s.never_integrated + s.unknown + s.current + s.pending + s.overdue
    }

    fn accumulate(&mut self, other: &Self) {
        let (s, o) = (&mut self.statuses, &other.statuses);
        s.never_integrated += o.never_integrated;
        s.unknown += o.unknown;
        s.current += o.current;
        s.pending += o.pending;
        s.overdue += o.overdue;
        let (v, o) = (&mut self.verdicts, &other.verdicts);
        v.pass += o.pass;
        v.fail += o.fail;
        v.error += o.error;
        let (r, o) = (&mut self.outcomes, &other.outcomes);
        r.met += o.met;
        r.failing += o.failing;
        r.outdated += o.outdated;
        r.missing += o.missing;
        r.no_evidence += o.no_evidence;
        r.waived += o.waived;
        self.monitoring.lenient += other.monitoring.lenient;
        self.monitoring.ignored += other.monitoring.ignored;
        if let (Some(states), Some(other)) = (&mut self.states, &other.states) {
            states.in_order += other.in_order;
            states.to_fix += other.to_fix;
            states.not_checked += other.not_checked;
            states.exempt += other.exempt;
        }
        self.without_history += other.without_history;
    }
}

/// The platform, host and name of an owner.
type OwnerKey = (String, String, String);

/// The repositories of an owner and the change of each series of counts on each day.
type OwnerChanges = (i64, BTreeMap<(String, String), Vec<i64>>);

#[derive(Serialize)]
struct OwnerCompliance {
    platform: String,
    host: String,
    owner: String,
    repositories: i64,
    recorded_since: Option<NaiveDate>,
    days: Vec<Day>,
}

#[derive(Serialize)]
pub(crate) struct Compliance {
    repositories: i64,
    recorded_since: Option<NaiveDate>,
    days: Vec<Day>,
    owners: Vec<OwnerCompliance>,
}

/// The counts of each day of the period over the visible repositories of the scope, in total and
/// per owner: for a scope that is a set of repositories from the kept end-of-day state once its
/// backfill is complete, otherwise from the state intervals and monitoring events.
pub(crate) async fn compliance(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Compliance, sqlx::Error> {
    let dates: Vec<NaiveDate> = period
        .first
        .iter_days()
        .take_while(|day| *day <= period.last)
        .collect();
    let states = scope.names_repositories();
    let owners = match kept_until(pool, scope).await? {
        Some(closed) => kept_counts(pool, scope, period, visible, &dates, &closed).await?,
        None => interval_counts(pool, scope, period, visible, &dates, states).await?,
    };
    let recorded = recorded_by_owner(pool, scope, period, History::StateIntervals, visible).await?;
    let mut total = Compliance {
        repositories: 0,
        recorded_since: recorded.values().min().copied(),
        days: days(&dates, states),
        owners: Vec::new(),
    };
    for ((platform, host, owner), (repositories, mut days)) in owners {
        for (day, sum) in days.iter_mut().zip(&mut total.days) {
            day.without_history = repositories - day.with_history();
            sum.accumulate(day);
        }
        total.repositories += repositories;
        total.owners.push(OwnerCompliance {
            recorded_since: recorded
                .get(&(platform.clone(), host.clone(), owner.clone()))
                .copied(),
            platform,
            host,
            owner,
            repositories,
            days,
        });
    }
    Ok(total)
}

/// The last closed day of the kept end-of-day state, when a scope that is a set of repositories can
/// read it: once its backfill has completed.
async fn kept_until(pool: &PgPool, scope: &Scope) -> Result<Option<Closed>, sqlx::Error> {
    if !scope.names_repositories() {
        return Ok(None);
    }
    let backfilled: bool = sqlx::query_scalar(
        "select exists (select 1 from backfills
                        where name = 'repository-days' and completed_at is not null)",
    )
    .fetch_one(pool)
    .await?;
    if backfilled {
        repository_days::last_closed(pool).await
    } else {
        Ok(None)
    }
}

/// Binds the repositories, the index of the owner of each and the days from `first` to `last` to a
/// statement over the kept rows, or over the days after them when `open`.
fn bind_days<'q>(
    statement: &'static str,
    repositories: &'q [i64],
    owners: Option<&'q [i32]>,
    (first, last): (NaiveDate, NaiveDate),
    closed: &Closed,
    open: bool,
) -> Query<'q, sqlx::Postgres, PgArguments> {
    let query = sqlx::query(statement)
        .bind(repositories)
        .bind(owners)
        .bind(first)
        .bind(last);
    if open {
        query
            .bind(closed.last_day)
            .bind(closed.ended_at)
            .bind(closed.last_ended)
    } else {
        query.bind(closed.last_ended)
    }
}

/// A day without counts for each date, with the states of the repositories when `states`.
fn days(dates: &[NaiveDate], states: bool) -> Vec<Day> {
    dates.iter().map(|date| Day::new(*date, states)).collect()
}

/// The repositories of each owner and its counts on each day.
type OwnerDays = BTreeMap<OwnerKey, (i64, Vec<Day>)>;

/// The counts from the kept end-of-day state: the repositories in scope are resolved first and
/// passed to the statement over the rows as an array.
async fn kept_counts(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
    dates: &[NaiveDate],
    closed: &Closed,
) -> Result<OwnerDays, sqlx::Error> {
    let scoped = bind_report(
        report_statement!("report_scoped.sql"),
        visible,
        scope,
        period,
    )
    .fetch_all(pool)
    .await?;
    let mut keys: Vec<OwnerKey> = Vec::new();
    let mut counts: Vec<(i64, Vec<Day>)> = Vec::new();
    let (mut repositories, mut indexes) = (Vec::new(), Vec::new());
    for row in &scoped {
        let key: OwnerKey = (
            row.try_get("platform")?,
            row.try_get("host")?,
            row.try_get("owner")?,
        );
        if keys.last() != Some(&key) {
            keys.push(key);
            counts.push((0, days(dates, true)));
        }
        if let Some(owner) = counts.last_mut() {
            owner.0 += 1;
        }
        repositories.push(row.try_get::<i64, _>("repository_id")?);
        indexes.push(i32::try_from(keys.len() - 1).unwrap_or(i32::MAX));
    }
    let mut statements = vec![(KEPT_DAYS, false)];
    if period.last > closed.last_ended {
        statements.push((OPEN_DAYS, true));
    }
    for (statement, open) in statements {
        let days = (period.first, period.last);
        let rows = bind_days(statement, &repositories, Some(&indexes), days, closed, open)
            .fetch_all(pool)
            .await?;
        for row in &rows {
            let row = KeptCounts::from_row(row)?;
            let index = usize::try_from((row.day - period.first).num_days()).unwrap_or_default();
            if let Some(day) = usize::try_from(row.owner)
                .ok()
                .and_then(|owner| counts.get_mut(owner))
                .and_then(|(_, days)| days.get_mut(index))
            {
                row.count(day);
            }
        }
    }
    Ok(keys.into_iter().zip(counts).collect())
}

/// The days up to the last closed day, read from the kept rows.
const KEPT_DAYS: &str = concat!(
    "with ",
    include_str!("repository_day_codes.sql"),
    ", ",
    include_str!("report_compliance_kept.sql"),
    ", ",
    include_str!("report_compliance_counted.sql")
);

/// The days after the last closed day, from its rows and the series changed since.
const OPEN_DAYS: &str = concat!(
    "with ",
    include_str!("repository_day_codes.sql"),
    ", ",
    include_str!("report_compliance_open.sql"),
    ", ",
    include_str!("report_compliance_counted.sql")
);

/// The counts of one owner on one day from the end-of-day states of its repositories.
#[derive(FromRow)]
struct KeptCounts {
    owner: i32,
    day: NaiveDate,
    never_integrated: i64,
    unknown: i64,
    current: i64,
    pending: i64,
    overdue: i64,
    pass: i64,
    fail: i64,
    error: i64,
    lenient: i64,
    ignored: i64,
    in_order: i64,
    to_fix: i64,
    not_checked: i64,
    exempt: i64,
    met: i64,
    failing: i64,
    outdated: i64,
    missing: i64,
    no_evidence: i64,
    waived: i64,
}

impl KeptCounts {
    fn count(self, day: &mut Day) {
        day.statuses = Statuses {
            never_integrated: self.never_integrated,
            unknown: self.unknown,
            current: self.current,
            pending: self.pending,
            overdue: self.overdue,
        };
        day.verdicts = Verdicts {
            pass: self.pass,
            fail: self.fail,
            error: self.error,
        };
        day.monitoring = Monitoring {
            lenient: self.lenient,
            ignored: self.ignored,
        };
        day.outcomes = Outcomes {
            met: self.met,
            failing: self.failing,
            outdated: self.outdated,
            missing: self.missing,
            no_evidence: self.no_evidence,
            waived: self.waived,
        };
        day.states = Some(States {
            in_order: self.in_order,
            to_fix: self.to_fix,
            not_checked: self.not_checked,
            exempt: self.exempt,
        });
    }
}

/// The counts from the state intervals and monitoring events, from the change of each series of
/// counts on each day at which it changes.
async fn interval_counts(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
    dates: &[NaiveDate],
    states: bool,
) -> Result<OwnerDays, sqlx::Error> {
    let rows = bind_report(
        report_statement!(
            "report_series.sql",
            "repository_day_codes.sql",
            "report_compliance.sql",
            "report_compliance_select.sql"
        ),
        visible,
        scope,
        period,
    )
    .fetch_all(pool)
    .await?;
    let mut owners: BTreeMap<OwnerKey, OwnerChanges> = BTreeMap::new();
    for row in &rows {
        let row = CountChange::from_row(row)?;
        let owner = owners
            .entry((row.platform, row.host, row.owner))
            .or_default();
        if row.dimension == "repositories" {
            owner.0 = row.change;
            continue;
        }
        let changes = owner
            .1
            .entry((row.dimension, row.outcome))
            .or_insert_with(|| vec![0; dates.len()]);
        let index = usize::try_from((row.day - period.first).num_days()).unwrap_or_default();
        if let Some(change) = changes.get_mut(index) {
            *change += row.change;
        }
    }
    Ok(owners
        .into_iter()
        .map(|(owner, (repositories, series))| {
            let mut days = days(dates, states);
            for ((dimension, outcome), changes) in &series {
                let mut count = 0;
                for (day, change) in days.iter_mut().zip(changes) {
                    count += change;
                    day.add(dimension, outcome, count);
                }
            }
            (owner, (repositories, days))
        })
        .collect())
}

#[derive(FromRow)]
struct ViolationRow {
    repository: String,
    rule_set_source: String,
    rule_set_path: String,
    rule_set_id: String,
    start: String,
    end: Option<String>,
    outcome: String,
    next_outcome: Option<String>,
    history_start: bool,
}

/// The visible repositories of the scope and the failing intervals of their counted Rule Sets
/// that intersect the period, or the intervals of every outcome but `not_required` when
/// `every_outcome`, each with the outcome that followed it.
/// The outcomes whose intervals the violation duration report lists.
#[derive(Clone, Copy)]
pub(crate) enum ViolationOutcomes {
    Failing,
    /// Every outcome that leaves a required Rule Set unmet: no evidence, missing, outdated and
    /// failing.
    Unmet,
    /// Every outcome but `not_required`.
    All,
}

pub(crate) async fn violations(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    outcomes: ViolationOutcomes,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_series.sql", "report_violations.sql"),
        visible,
        scope,
        period,
    )
    .bind(match outcomes {
        ViolationOutcomes::Failing => "failing",
        ViolationOutcomes::Unmet => "unmet",
        ViolationOutcomes::All => "all",
    })
    .fetch_all(pool)
    .await?;
    let violations = rows
        .iter()
        .map(|row| {
            ViolationRow::from_row(row).map(|row| {
                json!({
                    "repository": row.repository,
                    "set": {
                        "source": row.rule_set_source, "path": row.rule_set_path,
                        "id": row.rule_set_id
                    },
                    "start": row.start, "end": row.end, "outcome": row.outcome,
                    "next_outcome": row.next_outcome, "history_start": row.history_start
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "repositories": repository_count(pool, scope, period, visible).await?,
        "recorded_since":
            recorded_since(pool, scope, period, History::StateIntervals, visible).await?,
        "violations": violations
    }))
}

#[derive(FromRow)]
struct ExemptionRow {
    kind: String,
    repository: String,
    rule_set_source: Option<String>,
    rule_set_path: Option<String>,
    rule_set_id: Option<String>,
    start: String,
    end: Option<String>,
    history_start: bool,
    note: Option<String>,
    actor_id: Option<String>,
    actor_name: Option<String>,
    reason: Option<String>,
    expires: Option<String>,
    policy_source: Option<String>,
    policy_path: Option<String>,
    policy_ref: Option<String>,
    policy_version: Option<String>,
    policy_registration: Option<String>,
    policy_commit: Option<String>,
    policy_registered_at: Option<String>,
    sender: Option<String>,
}

impl ExemptionRow {
    fn into_json(self) -> Value {
        let mut exemption = json!({
            "kind": self.kind, "repository": self.repository, "start": self.start,
            "end": self.end
        });
        let fields = if let (Some(source), Some(path), Some(id)) =
            (self.rule_set_source, self.rule_set_path, self.rule_set_id)
        {
            let waiver = self.reason.map(|reason| {
                json!({
                    "reason": reason, "expires": self.expires,
                    "policy": {
                        "source": self.policy_source, "path": self.policy_path,
                        "ref": self.policy_ref, "version": self.policy_version,
                        "registration": self.policy_registration,
                        "commit": self.policy_commit,
                        "registered_at": self.policy_registered_at
                    },
                    "sender": self.sender
                })
            });
            json!({
                "set": { "source": source, "path": path, "id": id },
                "history_start": self.history_start, "waiver": waiver
            })
        } else {
            json!({ "note": self.note, "actor": self.actor_id, "actor_name": self.actor_name })
        };
        if let (Some(exemption), Value::Object(fields)) = (exemption.as_object_mut(), fields) {
            exemption.extend(fields);
        }
        exemption
    }
}

/// The visible repositories of the scope and their monitoring and waived intervals that intersect
/// the period.
pub(crate) async fn exemptions(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_series.sql", "report_exemptions.sql"),
        visible,
        scope,
        period,
    )
    .fetch_all(pool)
    .await?;
    let exemptions = rows
        .iter()
        .map(|row| ExemptionRow::from_row(row).map(ExemptionRow::into_json))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "repositories": repository_count(pool, scope, period, visible).await?,
        "recorded_since":
            recorded_since(pool, scope, period, History::StateIntervals, visible).await?,
        "exemptions": exemptions
    }))
}

/// The history that a report reads, which begins on different days for each kind.
#[derive(Clone, Copy)]
enum History {
    StateIntervals,
    RuleResults,
    Pushes,
    Checks,
}

impl History {
    fn statement(self) -> &'static str {
        match self {
            Self::StateIntervals => report_statement!("report_recorded_since_state_intervals.sql"),
            Self::RuleResults => report_statement!("report_recorded_since_rule_results.sql"),
            Self::Pushes => report_statement!("report_recorded_since_pushes.sql"),
            Self::Checks => report_statement!("report_recorded_since_checks.sql"),
        }
    }
}

/// The day of the earliest record of `history` of the repositories in scope, per owner that
/// has one.
async fn recorded_by_owner(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    history: History,
    visible: Visibility,
) -> Result<BTreeMap<OwnerKey, NaiveDate>, sqlx::Error> {
    let rows = bind_report(history.statement(), visible, scope, period)
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| {
            Ok((
                (
                    row.try_get("platform")?,
                    row.try_get("host")?,
                    row.try_get("owner")?,
                ),
                row.try_get("recorded_since")?,
            ))
        })
        .collect()
}

/// The day of the earliest record of `history` of the repositories in scope, or `None`
/// without one.
async fn recorded_since(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    history: History,
    visible: Visibility,
) -> Result<Option<NaiveDate>, sqlx::Error> {
    Ok(recorded_by_owner(pool, scope, period, history, visible)
        .await?
        .into_values()
        .min())
}

async fn repository_count(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<i64, sqlx::Error> {
    let row = bind_report(
        report_statement!("report_count.sql"),
        visible,
        scope,
        period,
    )
    .fetch_one(pool)
    .await?;
    sqlx::Row::try_get(&row, 0)
}

/// What applied to one repository at the end of a day and its state then, or the empty answer
/// for a repository that the viewer cannot see.
pub(crate) async fn point_in_time(
    pool: &PgPool,
    repository: &str,
    date: NaiveDate,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let state: Option<Json<Value>> = sqlx::query_scalar(concat!(
        "with visible as (",
        visible_repositories_sql!("$1", "$2"),
        "), repositories as (
             select platform, host, owner, repository_id, archived, fork
             from repository_inventory
             where repository_id = (select repository_id from repository_names where name = $3)
               and repository_id in (select repository_id from visible)
         ), evaluation_date as (select $4::date as day), ",
        include_str!("report_point_in_time.sql"),
        ", ",
        include_str!("policy_evaluation.sql"),
        ", ",
        include_str!("report_point_in_time_select.sql")
    ))
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .bind(repository)
    .bind(date)
    .fetch_optional(pool)
    .await?;
    Ok(match state {
        Some(Json(state)) => state,
        None => json!({
            "repositories": 0, "history": false, "status": null, "check": null, "monitoring": null,
            "policies": [], "sets": []
        }),
    })
}

/// The state of each repository at the end of one day, from the kept rows up to the last closed
/// day.
const KEPT_STATES: &str = concat!(
    "with ",
    include_str!("repository_day_codes.sql"),
    ", ",
    include_str!("report_compliance_kept.sql"),
    " ",
    include_str!("report_state_changes_kept.sql")
);

/// The state of each repository at the end of one day after the last closed day.
const OPEN_STATES: &str = concat!(
    "with ",
    include_str!("repository_day_codes.sql"),
    ", ",
    include_str!("report_compliance_open.sql"),
    " ",
    include_str!("report_state_changes_kept.sql")
);

/// The most repositories that the read of the state changes between two days lists.
pub(crate) const MAX_STATE_CHANGES: usize = 500;

/// The state of the repositories in scope at the end of the first and of the last day of the
/// period, each as the compliance report counts it, null without one.
async fn states_on_both_days(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Vec<(String, Option<String>, Option<String>)>, sqlx::Error> {
    let Some(closed) = kept_until(pool, scope).await? else {
        return bind_report(
            report_statement!(
                "report_series.sql",
                "repository_day_codes.sql",
                "report_compliance.sql",
                "report_state_changes.sql"
            ),
            visible,
            scope,
            period,
        )
        .try_map(|row: sqlx::postgres::PgRow| {
            Ok((
                row.try_get("repository")?,
                row.try_get("first_state")?,
                row.try_get("last_state")?,
            ))
        })
        .fetch_all(pool)
        .await;
    };
    let scoped: Vec<(i64, String)> = bind_report(
        report_statement!("report_scoped.sql"),
        visible,
        scope,
        period,
    )
    .try_map(|row: sqlx::postgres::PgRow| {
        Ok((row.try_get("repository_id")?, row.try_get("repository")?))
    })
    .fetch_all(pool)
    .await?;
    let repositories: Vec<i64> = scoped.iter().map(|(repository, _)| *repository).collect();
    let mut states = Vec::with_capacity(2);
    for day in [period.first, period.last] {
        let open = day > closed.last_ended;
        let statement = if open { OPEN_STATES } else { KEPT_STATES };
        let rows: Vec<(i64, String)> =
            bind_days(statement, &repositories, None, (day, day), &closed, open)
                .try_map(|row| <(i64, String)>::from_row(&row))
                .fetch_all(pool)
                .await?;
        states.push(
            rows.into_iter()
                .collect::<std::collections::HashMap<_, _>>(),
        );
    }
    Ok(scoped
        .into_iter()
        .map(|(repository, name)| {
            let first = states[0].get(&repository).cloned();
            let last = states[1].get(&repository).cloned();
            (name, first, last)
        })
        .collect())
}

/// The repositories in scope whose state at the end of the last day of the period differs from
/// the one at the end of its first day, those that became to fix first and then by name, at most
/// `MAX_STATE_CHANGES`, with their number and the number per change of state.
pub(crate) async fn state_changes(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let states = states_on_both_days(pool, scope, period, visible).await?;
    let repositories = states.len();
    let mut changed: Vec<_> = states
        .into_iter()
        .filter(|(_, first, last)| first != last)
        .collect();
    let to_fix = |state: &Option<String>| state.as_deref() == Some("to_fix");
    // Those that became to fix sort first: their key is false.
    changed.sort_by_key(|(repository, first, last)| {
        (!to_fix(last) || to_fix(first), repository.clone())
    });
    let mut transitions: BTreeMap<(Option<String>, Option<String>), i64> = BTreeMap::new();
    for (_, first, last) in &changed {
        *transitions
            .entry((first.clone(), last.clone()))
            .or_default() += 1;
    }
    Ok(json!({
        "repositories": repositories,
        "total": changed.len(),
        "transitions": transitions
            .into_iter()
            .map(|((from, to), count)| json!({ "from": from, "to": to, "repositories": count }))
            .collect::<Vec<_>>(),
        "entries": changed
            .iter()
            .take(MAX_STATE_CHANGES)
            .map(|(repository, from, to)| json!({ "repository": repository, "from": from, "to": to }))
            .collect::<Vec<_>>(),
    }))
}

/// The most releases that the read of the releases of a scope lists; it states how many there are.
pub(crate) const MAX_RELEASES: i64 = 500;

#[derive(FromRow)]
struct ReleaseRow {
    #[sqlx(flatten)]
    release: database::Release,
    total: i64,
}

/// The releases of the repositories of a scope received within a period, newest first, at most
/// `MAX_RELEASES`, each with its verdict, and their number.
pub(crate) async fn releases(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let mut rows: Vec<ReleaseRow> = bind_report(
        report_statement!("report_releases.sql"),
        visible,
        scope,
        period,
    )
    .bind(MAX_RELEASES)
    .try_map(|row| ReleaseRow::from_row(&row))
    .fetch_all(pool)
    .await?;
    database::add_release_verdicts(
        pool,
        rows.iter_mut().map(|row| &mut row.release),
        false,
        visible,
    )
    .await?;
    Ok(json!({
        "total": rows.first().map_or(0, |row| row.total),
        "entries": rows.iter().map(|row| &row.release).collect::<Vec<_>>(),
    }))
}

/// The most deployments that the read of the deployments of a scope lists; it states how many there
/// are.
pub(crate) const MAX_DEPLOYMENTS: i64 = 500;

#[derive(FromRow, Serialize)]
struct DeploymentRow {
    #[serde(flatten)]
    #[sqlx(flatten)]
    deployment: database::Deployment,
    current: bool,
    #[serde(skip)]
    total: i64,
}

/// The deployment events of the repositories of a scope received within a period, those replaced
/// since included, newest first, at most `MAX_DEPLOYMENTS`, each with its verdict, and their
/// number.
pub(crate) async fn deployments(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let mut rows: Vec<DeploymentRow> = bind_report(
        report_statement!("report_deployments.sql"),
        visible,
        scope,
        period,
    )
    .bind(MAX_DEPLOYMENTS)
    .try_map(|row| DeploymentRow::from_row(&row))
    .fetch_all(pool)
    .await?;
    database::add_deployment_verdicts(
        pool,
        rows.iter_mut().map(|row| &mut row.deployment),
        visible,
    )
    .await?;
    Ok(json!({
        "total": rows.first().map_or(0, |row| row.total),
        "entries": rows,
    }))
}

/// The most entries of a ranked list of a report; the report states how many there are.
pub(crate) const MAX_RANKED: i64 = 100;

/// A rule version at an execution point, as the rule result aggregates key it: a rule without
/// metadata under its result ID with an empty source, path and version.
pub(crate) struct RuleKey {
    pub source: String,
    pub path: String,
    pub id: String,
    pub version: String,
    pub execution_point: String,
}

#[derive(FromRow)]
struct RuleRow {
    rule_source: String,
    rule_path: String,
    rule_local_id: String,
    rule_version: String,
    execution_point: String,
}

impl RuleRow {
    fn rule(&self) -> Value {
        json!({
            "source": self.rule_source, "path": self.rule_path, "id": self.rule_local_id,
            "version": self.rule_version
        })
    }
}

#[derive(FromRow)]
struct EffectivenessRow {
    #[sqlx(flatten)]
    key: RuleRow,
    runs: i64,
    not_run: i64,
    failures: i64,
    errors: i64,
    last_failure: Option<NaiveDate>,
    failed: bool,
    total: i64,
}

/// A share of a count, or `null` without any.
fn share(part: i64, whole: i64) -> Value {
    if whole > 0 {
        json!(exact(part) / exact(whole))
    } else {
        Value::Null
    }
}

/// A non-negative count as a float, exact up to 2^53, from its upper and lower 32 bits.
fn exact(count: i64) -> f64 {
    let count = u64::try_from(count).unwrap_or_default();
    let upper = u32::try_from(count >> 32).unwrap_or(u32::MAX);
    let lower = u32::try_from(count & u64::from(u32::MAX)).unwrap_or_default();
    f64::from(upper) * 4_294_967_296.0 + f64::from(lower)
}

fn ranked(total: i64, entries: Vec<Value>) -> Value {
    json!({ "total": total, "entries": Value::Array(entries) })
}

fn period_dates(period: &Period) -> impl Iterator<Item = NaiveDate> + '_ {
    period
        .first
        .iter_days()
        .take_while(|day| *day <= period.last)
}

/// The runs, failures and errors of each rule version and execution point in the visible
/// repositories of the scope within the period, those that failed apart from those that never
/// failed (ranked by errors and listing only those with an error when `by_errors`), and the runs,
/// failures and errors per day of a selected one.
pub(crate) async fn rule_effectiveness(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    rule: Option<&RuleKey>,
    by_errors: bool,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_rule_effectiveness.sql"),
        visible,
        scope,
        period,
    )
    .bind(MAX_RANKED)
    .bind(by_errors)
    .fetch_all(pool)
    .await?;
    let (mut failed, mut never_failed) = ((0, Vec::new()), (0, Vec::new()));
    for row in &rows {
        let row = EffectivenessRow::from_row(row)?;
        let rule = row.key.rule();
        if row.failed {
            failed.0 = row.total;
            failed.1.push(json!({
                "rule": rule, "execution_point": row.key.execution_point, "runs": row.runs,
                "not_run": row.not_run, "failures": row.failures, "errors": row.errors, "failure_rate": share(row.failures, row.runs),
                "last_failure": row.last_failure
            }));
        } else {
            never_failed.0 = row.total;
            never_failed.1.push(json!({
                "rule": rule, "execution_point": row.key.execution_point, "runs": row.runs,
                "not_run": row.not_run
            }));
        }
    }
    let series = match rule {
        Some(rule) => Some(rule_series(pool, scope, period, rule, visible).await?),
        None => None,
    };
    Ok(json!({
        "repositories": repository_count(pool, scope, period, visible).await?,
        "recorded_since":
            recorded_since(pool, scope, period, History::RuleResults, visible).await?,
        "failed": ranked(failed.0, failed.1),
        "never_failed": ranked(never_failed.0, never_failed.1),
        "series": series
    }))
}

async fn rule_series(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    rule: &RuleKey,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_rule_series.sql"),
        visible,
        scope,
        period,
    )
    .bind(&rule.source)
    .bind(&rule.path)
    .bind(&rule.id)
    .bind(&rule.version)
    .bind(&rule.execution_point)
    .fetch_all(pool)
    .await?;
    let mut counted = BTreeMap::new();
    for row in &rows {
        let day: NaiveDate = row.try_get("day")?;
        let counts: (i64, i64, i64, i64) = (
            row.try_get("runs")?,
            row.try_get("not_run")?,
            row.try_get("failures")?,
            row.try_get("errors")?,
        );
        counted.insert(day, counts);
    }
    let days: Vec<Value> = period_dates(period)
        .map(|date| {
            let (runs, not_run, failures, errors) = counted.get(&date).copied().unwrap_or_default();
            json!({
                "date": date, "runs": runs, "not_run": not_run, "failures": failures,
                "errors": errors
            })
        })
        .collect();
    Ok(json!({
        "rule": {
            "source": rule.source, "path": rule.path, "id": rule.id, "version": rule.version
        },
        "execution_point": rule.execution_point,
        "days": days
    }))
}

/// One rule identity and, when given, one version and one execution point of it, as the read of
/// where a rule failed selects it.
pub(crate) struct RuleFilter {
    pub source: String,
    pub path: String,
    pub id: String,
    pub version: Option<String>,
    pub execution_point: Option<String>,
}

#[derive(FromRow)]
struct RuleFailureRow {
    repository: Option<String>,
    runs: Option<i64>,
    failures: Option<i64>,
    errors: Option<i64>,
    last_failure_at: Option<String>,
    failed_attestation: Option<String>,
    errored_attestation: Option<String>,
    total: i64,
    ran: i64,
}

/// The visible repositories in which the rule failed within the period, ranked by failures and
/// then the last failure, with the newest attestation in which the rule failed in each, the
/// number of those repositories and the number of visible repositories in which the rule ran.
pub(crate) async fn rule_failures(
    pool: &PgPool,
    rule: &RuleFilter,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let every_visible = Scope::Selection {
        organization: None,
        mine: false,
        filters: SelectionFilters::default(),
    };
    let rows = bind_report(
        report_statement!("rule_failures.sql"),
        visible,
        &every_visible,
        period,
    )
    .bind(&rule.source)
    .bind(&rule.path)
    .bind(&rule.id)
    .bind(&rule.version)
    .bind(&rule.execution_point)
    .bind(MAX_RANKED)
    .fetch_all(pool)
    .await?;
    let (mut total, mut ran, mut entries) = (0, 0, Vec::new());
    for row in &rows {
        let row = RuleFailureRow::from_row(row)?;
        (total, ran) = (row.total, row.ran);
        if let Some(repository) = row.repository {
            entries.push(json!({
                "repository": repository, "runs": row.runs, "failures": row.failures,
                "errors": row.errors, "last_failure_at": row.last_failure_at,
                "failed_attestation": row.failed_attestation,
                "errored_attestation": row.errored_attestation
            }));
        }
    }
    Ok(json!({ "repositories": ran, "total": total, "entries": entries }))
}

#[derive(FromRow)]
struct FrictionRow {
    day: NaiveDate,
    point: Option<String>,
    commits: i64,
    repeated: i64,
    runs: i64,
    runs_not_passed: i64,
}

/// The pushed commits, and per execution point those with runs and with more than one run, and
/// their runs and runs not passed.
#[derive(Default)]
struct Friction {
    commits: i64,
    points: BTreeMap<String, [i64; 4]>,
}

impl Friction {
    fn add(&mut self, row: &FrictionRow) {
        match &row.point {
            None => self.commits += row.commits,
            Some(point) => {
                let counts = self.points.entry(point.clone()).or_default();
                for (count, value) in counts.iter_mut().zip([
                    row.commits,
                    row.repeated,
                    row.runs,
                    row.runs_not_passed,
                ]) {
                    *count += value;
                }
            }
        }
    }

    fn points(&self) -> Vec<Value> {
        self.points
            .iter()
            .map(|(point, [commits, repeated, runs, runs_not_passed])| {
                json!({
                    "execution_point": point, "commits_with_runs": commits,
                    "commits_with_repeats": repeated, "runs": runs,
                    "runs_not_passed": runs_not_passed, "mean_runs": share(*runs, *commits),
                    "repeat_share": share(*repeated, *commits)
                })
            })
            .collect()
    }
}

/// The runs per commit of the visible repositories of the scope first pushed within the period,
/// per day and execution point and over the period, and the rules whose failures held up most of
/// them.
pub(crate) async fn hook_friction(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_hook_friction.sql"),
        visible,
        scope,
        period,
    )
    .fetch_all(pool)
    .await?;
    let mut days: BTreeMap<NaiveDate, Friction> = BTreeMap::new();
    let mut total = Friction::default();
    for row in &rows {
        let row = FrictionRow::from_row(row)?;
        days.entry(row.day).or_default().add(&row);
        total.add(&row);
    }
    let rules = bind_report(
        report_statement!("report_hook_friction_rules.sql"),
        visible,
        scope,
        period,
    )
    .bind(MAX_RANKED)
    .fetch_all(pool)
    .await?;
    let mut rules_total = 0;
    let mut entries = Vec::new();
    for row in &rules {
        let key = RuleRow::from_row(row)?;
        rules_total = row.try_get("total")?;
        entries.push(json!({
            "rule": key.rule(), "execution_point": key.execution_point,
            "runs_not_passed": row.try_get::<i64, _>("runs_not_passed")?,
            "commits": row.try_get::<i64, _>("commits")?
        }));
    }
    let days: Vec<Value> = period_dates(period)
        .map(|date| {
            let day = days.remove(&date).unwrap_or_default();
            json!({ "date": date, "commits": day.commits, "points": day.points() })
        })
        .collect();
    Ok(json!({
        "repositories": repository_count(pool, scope, period, visible).await?,
        "recorded_since": recorded_since(pool, scope, period, History::Pushes, visible).await?,
        "commits": total.commits,
        "points": total.points(),
        "days": days,
        "rules": ranked(rules_total, entries)
    }))
}

#[derive(FromRow)]
struct CoverageRow {
    kind: String,
    day: Option<NaiveDate>,
    repository: Option<String>,
    sender: Option<String>,
    agent: Option<String>,
    commits: i64,
    covered: i64,
    total: i64,
}

/// The share of the commits of the visible repositories of the scope first checked within the
/// period to which local runs resolve, per day, per repository and per repository, sender and
/// agent of their first check.
pub(crate) async fn hook_coverage(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_hook_coverage.sql"),
        visible,
        scope,
        period,
    )
    .bind(MAX_RANKED)
    .fetch_all(pool)
    .await?;
    let mut days = BTreeMap::new();
    let (mut repositories, mut senders) = ((0, Vec::new()), (0, Vec::new()));
    let (mut commits, mut covered) = (0, 0);
    for row in &rows {
        let row = CoverageRow::from_row(row)?;
        let counts = json!({
            "commits": row.commits, "covered": row.covered,
            "share": share(row.covered, row.commits)
        });
        let mut entry = json!({ "repository": row.repository });
        match (row.kind.as_str(), row.day) {
            ("day", Some(day)) => {
                commits += row.commits;
                covered += row.covered;
                days.insert(day, (row.commits, row.covered));
            }
            ("repository", _) => {
                merge(&mut entry, counts);
                repositories.0 = row.total;
                repositories.1.push(entry);
            }
            _ => {
                merge(
                    &mut entry,
                    json!({ "sender": row.sender, "agent": row.agent }),
                );
                merge(&mut entry, counts);
                senders.0 = row.total;
                senders.1.push(entry);
            }
        }
    }
    let days: Vec<Value> = period_dates(period)
        .map(|date| {
            let (commits, covered) = days.get(&date).copied().unwrap_or_default();
            json!({
                "date": date, "commits": commits, "covered": covered,
                "share": share(covered, commits)
            })
        })
        .collect();
    Ok(json!({
        "repositories": repository_count(pool, scope, period, visible).await?,
        "recorded_since": recorded_since(pool, scope, period, History::Checks, visible).await?,
        "commits": commits,
        "covered": covered,
        "share": share(covered, commits),
        "days": days,
        "by_repository": ranked(repositories.0, repositories.1),
        "by_sender": ranked(senders.0, senders.1)
    }))
}

fn merge(entry: &mut Value, fields: Value) {
    if let (Some(entry), Value::Object(fields)) = (entry.as_object_mut(), fields) {
        entry.extend(fields);
    }
}

/// The versions of a Rule Set that visible repositories used in a period, each with the first and
/// last day it was used and the number of repositories that used it on each day of the period.
pub(crate) async fn rule_set_versions(
    pool: &PgPool,
    set: (&str, &str, &str),
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let Json(versions): Json<Value> = sqlx::query_scalar(concat!(
        "with visible as (",
        visible_repositories_sql!("$1", "$2"),
        "), ",
        include_str!("report_rule_set_versions.sql")
    ))
    .bind(visible.viewer)
    .bind(visible.max_age_seconds)
    .bind(set.0)
    .bind(set.1)
    .bind(set.2)
    .bind(period.first)
    .bind(period.last)
    .bind(period.include_archived)
    .fetch_one(pool)
    .await?;
    Ok(json!({
        "set": { "source": set.0, "path": set.1, "id": set.2 },
        "versions": versions
    }))
}
