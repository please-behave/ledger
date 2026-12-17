use crate::viewer_access::{Visibility, visible_repositories_sql};
use chrono::NaiveDate;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, postgres::PgArguments, query::Query, types::Json};
use std::collections::BTreeMap;

// Each report over a period is the CTE `visible` of the viewer followed by `report_scope.sql`,
// which selects the visible repositories of the scope, and the statement of the report. The
// parameters are the viewer ($1, $2), the scope ($3 to $6) and the first and last day ($7, $8).

/// The longest period of a report, in days.
pub(crate) const MAX_PERIOD_DAYS: i64 = 400;

/// The repositories a report sums over.
pub(crate) enum Scope {
    Owner {
        platform: String,
        host: String,
        owner: String,
    },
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
}

impl Scope {
    fn kind(&self) -> &'static str {
        match self {
            Self::Owner { .. } => "owner",
            Self::Repository(_) => "repository",
            Self::Policy { .. } => "policy",
            Self::RuleSet { .. } => "rule_set",
        }
    }

    fn parts(&self) -> [&str; 3] {
        match self {
            Self::Owner {
                platform,
                host,
                owner,
            } => [platform, host, owner],
            Self::Repository(repository) => [repository, "", ""],
            Self::Policy {
                source,
                path,
                reference,
            } => [source, path, reference],
            Self::RuleSet { source, path, id } => [source, path, id],
        }
    }
}

/// A period of whole UTC days, from the first to the last one.
pub(crate) struct Period {
    pub first: NaiveDate,
    pub last: NaiveDate,
}

macro_rules! report_statement {
    ($report:literal) => {
        concat!(
            "with visible as (",
            visible_repositories_sql!("$1", "$2"),
            "), ",
            include_str!("report_scope.sql"),
            ", ",
            include_str!($report)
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
    sqlx::query(statement)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds)
        .bind(scope.kind())
        .bind(first)
        .bind(second)
        .bind(third)
        .bind(period.first)
        .bind(period.last)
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

#[derive(Clone, Serialize)]
struct Day {
    date: NaiveDate,
    without_history: i64,
    statuses: Statuses,
    verdicts: Verdicts,
    outcomes: Outcomes,
    monitoring: Monitoring,
}

impl Day {
    fn new(date: NaiveDate) -> Self {
        Self {
            date,
            without_history: 0,
            statuses: Statuses::default(),
            verdicts: Verdicts::default(),
            outcomes: Outcomes::default(),
            monitoring: Monitoring::default(),
        }
    }

    /// Adds the count of one series: a recorded status, a Rule Set outcome or a monitoring mode.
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
    days: Vec<Day>,
}

#[derive(Serialize)]
pub(crate) struct Compliance {
    repositories: i64,
    days: Vec<Day>,
    owners: Vec<OwnerCompliance>,
}

/// The counts of each day of the period over the visible repositories of the scope, in total and
/// per owner.
pub(crate) async fn compliance(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Compliance, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_compliance.sql"),
        visible,
        scope,
        period,
    )
    .fetch_all(pool)
    .await?;
    let dates: Vec<NaiveDate> = period
        .first
        .iter_days()
        .take_while(|day| *day <= period.last)
        .collect();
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
    let mut total = Compliance {
        repositories: 0,
        days: dates.iter().copied().map(Day::new).collect(),
        owners: Vec::new(),
    };
    for ((platform, host, owner), (repositories, series)) in owners {
        let mut days: Vec<Day> = dates.iter().copied().map(Day::new).collect();
        for ((dimension, outcome), changes) in &series {
            let mut count = 0;
            for (day, change) in days.iter_mut().zip(changes) {
                count += change;
                day.add(dimension, outcome, count);
            }
        }
        for (day, sum) in days.iter_mut().zip(&mut total.days) {
            day.without_history = repositories - day.with_history();
            sum.accumulate(day);
        }
        total.repositories += repositories;
        total.owners.push(OwnerCompliance {
            platform,
            host,
            owner,
            repositories,
            days,
        });
    }
    Ok(total)
}

#[derive(FromRow)]
struct ViolationRow {
    repository: String,
    rule_set_source: String,
    rule_set_path: String,
    rule_set_id: String,
    start: String,
    end: Option<String>,
    history_start: bool,
}

/// The visible repositories of the scope and the failing intervals of their counted Rule Sets
/// that intersect the period.
pub(crate) async fn violations(
    pool: &PgPool,
    scope: &Scope,
    period: &Period,
    visible: Visibility,
) -> Result<Value, sqlx::Error> {
    let rows = bind_report(
        report_statement!("report_violations.sql"),
        visible,
        scope,
        period,
    )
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
                    "start": row.start, "end": row.end, "history_start": row.history_start
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "repositories": repository_count(pool, scope, period, visible).await?,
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
                        "ref": self.policy_ref, "version": self.policy_version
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
        report_statement!("report_exemptions.sql"),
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
        "exemptions": exemptions
    }))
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
             select platform, host, owner, name, repository, archived, fork
             from repository_inventory
             where repository = $3 and repository in (select repository from visible)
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
            "repositories": 0, "history": false, "status": null, "monitoring": null,
            "policies": [], "sets": []
        }),
    })
}
