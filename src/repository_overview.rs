use crate::config::OverviewConfig;
use crate::repository_selection::{SelectionFilters, repository_selection_sql};
use crate::viewer_access::{Visibility, visible_repositories_sql};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, types::Json};

#[derive(Serialize)]
pub(crate) struct RepositoryOverview {
    heartbeat: Heartbeat,
    repositories: Vec<RepositoryEntry>,
}

#[derive(Serialize)]
struct Heartbeat {
    completed_at: Option<DateTime<Utc>>,
    stale: bool,
}

#[derive(Serialize)]
struct RepositoryEntry {
    repository: String,
    platform: Option<String>,
    managed: bool,
    archived: bool,
    state: RepositoryState,
    status_token: &'static str,
    heartbeat_completed_at: Option<DateTime<Utc>>,
    latest_check: Option<CheckVerdict>,
    head: Option<ObservedHead>,
    policy: Option<PolicySummary>,
    policy_next: Option<PolicyChange>,
    since: Option<DateTime<Utc>>,
    pending_since: Option<DateTime<Utc>>,
    pending_age_seconds: Option<i64>,
    overdue_step: Option<usize>,
    overdue_steps: Option<usize>,
    observed_heads_since_evidence: i64,
    last_evidence_at: Option<DateTime<Utc>>,
    latest_release: Option<Release>,
    latest_deployment: Option<Deployment>,
    ownership_file: Option<String>,
    #[serde(flatten)]
    monitoring: CurrentSetting,
    #[serde(flatten)]
    administration: ViewerAdministration,
    #[serde(flatten)]
    permission: ViewerPermission,
}

#[derive(FromRow, Serialize)]
struct CurrentSetting {
    monitoring: String,
    monitoring_note: Option<String>,
    monitoring_set_by: Option<String>,
    monitoring_set_by_name: Option<String>,
    monitoring_set_at: Option<DateTime<Utc>>,
}

#[derive(FromRow, Serialize)]
struct ViewerAdministration {
    viewer_administers: bool,
    viewer_administers_owner: bool,
}

#[derive(FromRow, Serialize)]
struct ViewerPermission {
    viewer_permission: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum RepositoryState {
    Unknown,
    NeverIntegrated,
    Current,
    Pending,
    Overdue,
}

impl RepositoryState {
    fn token(self) -> &'static str {
        match self {
            Self::Unknown => "status-not-run",
            Self::NeverIntegrated => "status-failed",
            Self::Current => "status-passed",
            Self::Pending => "status-allowed",
            Self::Overdue => "status-warning",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::NeverIntegrated => "never_integrated",
            Self::Current => "current",
            Self::Pending => "pending",
            Self::Overdue => "overdue",
        }
    }
}

/// The outcome of the repository status as its history records it: the state on the ladder and,
/// once there is one, the verdict of the newest check attestation, as `current:PASS`.
fn recorded_outcome(state: RepositoryState, verdict: Option<&str>) -> String {
    match verdict {
        Some(verdict) => format!("{}:{verdict}", state.name()),
        None => state.name().to_owned(),
    }
}

#[derive(Serialize)]
struct CheckVerdict {
    id: String,
    commit: String,
    overall: String,
    received_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct ObservedHead {
    branch: String,
    commit: String,
    committed_at: DateTime<Utc>,
    observed_at: DateTime<Utc>,
    direct_evidence: bool,
}

#[derive(Serialize)]
struct PolicySummary {
    outcome: String,
    reasons: Vec<PolicyReason>,
    unmet_since: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct PolicyChange {
    date: NaiveDate,
    outcome: String,
    reasons: Vec<PolicyReason>,
}

#[derive(Deserialize, Serialize)]
struct PolicyReason {
    set: RuleSetKey,
    outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires: Option<NaiveDate>,
}

#[derive(Deserialize, Serialize)]
struct RuleSetKey {
    source: String,
    path: String,
    id: String,
}

#[derive(Serialize)]
struct Release {
    version: String,
    commit: String,
    received_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct Deployment {
    owner: String,
    name: String,
    received_at: DateTime<Utc>,
}

#[derive(FromRow)]
struct RepositoryFacts {
    now: DateTime<Utc>,
    repository: String,
    platform: Option<String>,
    archived: bool,
    completed_at: Option<DateTime<Utc>>,
    check_id: Option<String>,
    check_commit: Option<String>,
    check_overall: Option<String>,
    check_received_at: Option<DateTime<Utc>>,
    head_branch: Option<String>,
    head_commit: Option<String>,
    head_committed_at: Option<DateTime<Utc>>,
    head_observed_at: Option<DateTime<Utc>>,
    policy_outcome: Option<String>,
    policy_reasons: Option<Json<Vec<PolicyReason>>>,
    policy_unmet_since: Option<DateTime<Utc>>,
    policy_next_date: Option<NaiveDate>,
    policy_next_outcome: Option<String>,
    policy_next_reasons: Option<Json<Vec<PolicyReason>>>,
    first_uncovered_at: Option<DateTime<Utc>>,
    observed_heads_since_evidence: i64,
    status_outcome: Option<String>,
    status_step: Option<i32>,
    status_since: Option<DateTime<Utc>>,
    release_version: Option<String>,
    release_commit: Option<String>,
    release_received_at: Option<DateTime<Utc>>,
    deployment_owner: Option<String>,
    deployment_name: Option<String>,
    deployment_received_at: Option<DateTime<Utc>>,
    ownership_file: Option<String>,
    #[sqlx(flatten)]
    monitoring: CurrentSetting,
    #[sqlx(flatten)]
    administration: ViewerAdministration,
    #[sqlx(flatten)]
    permission: ViewerPermission,
}

impl RepositoryFacts {
    fn entry(self, config: &OverviewConfig) -> RepositoryEntry {
        let latest_check = self
            .check_id
            .zip(self.check_commit)
            .zip(self.check_overall.zip(self.check_received_at))
            .map(|((id, commit), (overall, received_at))| CheckVerdict {
                id,
                commit,
                overall,
                received_at,
            });
        let head = self
            .head_branch
            .zip(self.head_commit)
            .zip(self.head_committed_at.zip(self.head_observed_at))
            .map(
                |((branch, commit), (committed_at, observed_at))| ObservedHead {
                    branch,
                    commit,
                    committed_at,
                    observed_at,
                    direct_evidence: self.observed_heads_since_evidence == 0,
                },
            );
        let last_evidence_at = latest_check.as_ref().map(|check| check.received_at);
        let pending_since = last_evidence_at.and(self.first_uncovered_at);
        let pending_age_seconds = pending_since.map(|time| (self.now - time).num_seconds().max(0));
        let heartbeat_stale = stale(self.completed_at, self.now, config);
        let (state, overdue_step) = if heartbeat_stale {
            (RepositoryState::Unknown, None)
        } else {
            status(
                latest_check.is_some(),
                head.as_ref().map(|head| head.direct_evidence),
                pending_age_seconds,
                config,
            )
        };
        // The history disregards the heartbeat, so a stale repository has no interval of its own.
        let recorded = (!heartbeat_stale).then(|| {
            (
                recorded_outcome(
                    state,
                    latest_check.as_ref().map(|check| check.overall.as_str()),
                ),
                overdue_step.and_then(|step| i32::try_from(step).ok()),
            )
        });
        let since = self.status_since.filter(|_| {
            recorded
                == self
                    .status_outcome
                    .map(|outcome| (outcome, self.status_step))
        });
        RepositoryEntry {
            repository: self.repository,
            managed: self.platform.is_some(),
            archived: self.archived,
            platform: self.platform,
            state,
            status_token: state.token(),
            heartbeat_completed_at: self.completed_at,
            latest_check,
            head,
            policy: self
                .policy_outcome
                .zip(self.policy_reasons)
                .map(|(outcome, Json(reasons))| PolicySummary {
                    outcome,
                    reasons,
                    unmet_since: self.policy_unmet_since,
                }),
            policy_next: self
                .policy_next_date
                .zip(self.policy_next_outcome)
                .zip(self.policy_next_reasons)
                .map(|((date, outcome), Json(reasons))| PolicyChange {
                    date,
                    outcome,
                    reasons,
                }),
            since,
            pending_since,
            pending_age_seconds,
            overdue_step,
            overdue_steps: overdue_step.map(|_| config.overdue_step_seconds.len()),
            observed_heads_since_evidence: self.observed_heads_since_evidence,
            last_evidence_at,
            latest_release: self
                .release_version
                .zip(self.release_commit)
                .zip(self.release_received_at)
                .map(|((version, commit), received_at)| Release {
                    version,
                    commit,
                    received_at,
                }),
            latest_deployment: self
                .deployment_owner
                .zip(self.deployment_name)
                .zip(self.deployment_received_at)
                .map(|((owner, name), received_at)| Deployment {
                    owner,
                    name,
                    received_at,
                }),
            ownership_file: self.ownership_file,
            monitoring: self.monitoring,
            administration: self.administration,
            permission: self.permission,
        }
    }
}

fn status(
    checked: bool,
    direct_evidence: Option<bool>,
    pending_age_seconds: Option<i64>,
    config: &OverviewConfig,
) -> (RepositoryState, Option<usize>) {
    match (checked, direct_evidence, pending_age_seconds) {
        (false, _, _) => (RepositoryState::NeverIntegrated, None),
        (_, None, _) => (RepositoryState::Unknown, None),
        (_, Some(true), _) => (RepositoryState::Current, None),
        (_, _, Some(age)) if age >= config.grace_seconds => {
            let overdue_seconds = age - config.grace_seconds;
            let step = config
                .overdue_step_seconds
                .partition_point(|step| *step <= overdue_seconds);
            (RepositoryState::Overdue, Some(step))
        }
        (_, _, Some(_)) => (RepositoryState::Pending, None),
        _ => (RepositoryState::Unknown, None),
    }
}

/// The inputs of the status of one repository at `now`, as the status history reads them.
#[derive(FromRow)]
pub(crate) struct StatusFacts {
    pub repository: String,
    now: DateTime<Utc>,
    verdict: Option<String>,
    head: bool,
    first_uncovered_at: Option<DateTime<Utc>>,
    observed_heads_since_evidence: i64,
}

/// One interval of the status history from `valid_from` on.
pub(crate) struct StatusChange {
    pub valid_from: DateTime<Utc>,
    pub outcome: String,
    pub step: Option<i32>,
}

/// The status at `now` without regard to the heartbeat, followed by each later overdue step that
/// follows from the time alone while no fact changes.
pub(crate) fn status_timeline(facts: &StatusFacts, config: &OverviewConfig) -> Vec<StatusChange> {
    let pending_since = facts.verdict.as_ref().and(facts.first_uncovered_at);
    let direct_evidence = facts
        .head
        .then_some(facts.observed_heads_since_evidence == 0);
    let age = |time: DateTime<Utc>| pending_since.map(|since| (time - since).num_seconds().max(0));
    let (state, step) = status(
        facts.verdict.is_some(),
        direct_evidence,
        age(facts.now),
        config,
    );
    let outcome = |state| recorded_outcome(state, facts.verdict.as_deref());
    let mut timeline = vec![StatusChange {
        valid_from: facts.now,
        outcome: outcome(state),
        step: step.and_then(|step| i32::try_from(step).ok()),
    }];
    if let (Some(since), RepositoryState::Pending | RepositoryState::Overdue) =
        (pending_since, state)
    {
        let overdue_from = since + TimeDelta::seconds(config.grace_seconds);
        for (step, &boundary) in (1_i32..).zip(&config.overdue_step_seconds) {
            let valid_from = overdue_from + TimeDelta::seconds(boundary);
            if valid_from > facts.now {
                timeline.push(StatusChange {
                    valid_from,
                    outcome: outcome(RepositoryState::Overdue),
                    step: Some(step),
                });
            }
        }
    }
    timeline
}

fn stale(completed_at: Option<DateTime<Utc>>, now: DateTime<Utc>, config: &OverviewConfig) -> bool {
    completed_at.is_none_or(|time| now - time > config.heartbeat_staleness)
}

/// The repositories in the scope of one policy assignment, and of those only the ones with an
/// outcome against it.
pub(crate) struct AssignmentFilter {
    pub source: String,
    pub path: String,
    pub reference: String,
    pub position: i32,
    pub outcome: Option<String>,
}

// The CTE `filtered` of the visible repositories that the class ($4 to $7) and property ($8, $9)
// filters select, which `repository_overview.sql` reads when a filter is given.
macro_rules! selection_filtered {
    () => {
        concat!(
            "filtered as (select repository from visible where ",
            repository_selection_sql!("repository", "$4", "$5", "$6", "$7", "$8", "$9"),
            "), "
        )
    };
}

pub(crate) async fn read(
    pool: &PgPool,
    config: &OverviewConfig,
    include_archived: bool,
    visible: Visibility,
    filter: Option<&AssignmentFilter>,
    selection: &SelectionFilters,
) -> Result<RepositoryOverview, sqlx::Error> {
    let [
        class_source,
        class_path,
        class_ref,
        class_id,
        property,
        value,
    ] = selection.parameters();
    let rows: Vec<RepositoryFacts> = match filter {
        None => {
            sqlx::query_as(concat!(
                "with visible as (",
                visible_repositories_sql!("$2", "$3"),
                "), ",
                selection_filtered!(),
                include_str!("repository_overview.sql")
            ))
            .bind(include_archived)
            .bind(visible.viewer)
            .bind(visible.max_age_seconds)
            .bind(class_source)
            .bind(class_path)
            .bind(class_ref)
            .bind(class_id)
            .bind(property)
            .bind(value)
            .fetch_all(pool)
            .await?
        }
        // The repositories of the assignment replace the visible ones, so the rest of the
        // statement is the one of the unfiltered read.
        Some(filter) => {
            sqlx::query_as(concat!(
                "with viewable as (",
                visible_repositories_sql!("$2", "$3"),
                "), kept_stages as materialized (
                     -- One assignment of all visible repositories: a scan keeps only its stages.
                     select s.*
                     from repository_policy_requirement_stages as s
                     where (s.policy_source, s.policy_path, s.policy_ref, s.assignment) = ($10, $11, $12, $13)
                       and s.repository in (select repository from viewable)
                 ), selected as (
                     select $10::text as policy_source, $11::text as policy_path,
                            $12::text as policy_ref, $13::integer as assignment
                 ), ",
                include_str!("policy_assignment_state.sql"),
                ", ",
                include_str!("policy_outcome.sql"),
                ", visible as (
                     select repository from evaluated where outcome = $14
                     union
                     select repository from assignment_stages where $14::text is null
                 ), ",
                selection_filtered!(),
                include_str!("repository_overview.sql")
            ))
            .bind(include_archived)
            .bind(visible.viewer)
            .bind(visible.max_age_seconds)
            .bind(class_source)
            .bind(class_path)
            .bind(class_ref)
            .bind(class_id)
            .bind(property)
            .bind(value)
            .bind(&filter.source)
            .bind(&filter.path)
            .bind(&filter.reference)
            .bind(filter.position)
            .bind(&filter.outcome)
            .fetch_all(pool)
            .await?
        }
    };
    let oldest_sync = rows
        .iter()
        .filter(|facts| !facts.archived)
        .filter_map(|facts| facts.completed_at)
        .min();
    Ok(RepositoryOverview {
        heartbeat: Heartbeat {
            completed_at: oldest_sync,
            // Without a covering heartbeat the summary is stale at any time.
            stale: rows
                .first()
                .is_none_or(|facts| stale(oldest_sync, facts.now, config)),
        },
        repositories: rows.into_iter().map(|facts| facts.entry(config)).collect(),
    })
}
