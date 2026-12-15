use crate::config::OverviewConfig;
use crate::viewer_access::{Visibility, visible_repositories_sql};
use chrono::{DateTime, NaiveDate, Utc};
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
    pending_since: Option<DateTime<Utc>>,
    pending_age_seconds: Option<i64>,
    overdue_step: Option<usize>,
    overdue_steps: Option<usize>,
    observed_heads_since_evidence: i64,
    last_evidence_at: Option<DateTime<Utc>>,
    latest_release: Option<Release>,
    latest_deployment: Option<Deployment>,
    #[serde(flatten)]
    monitoring: CurrentSetting,
    #[serde(flatten)]
    administration: ViewerAdministration,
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
    policy_next_date: Option<NaiveDate>,
    policy_next_outcome: Option<String>,
    policy_next_reasons: Option<Json<Vec<PolicyReason>>>,
    first_uncovered_at: Option<DateTime<Utc>>,
    observed_heads_since_evidence: i64,
    release_version: Option<String>,
    release_commit: Option<String>,
    release_received_at: Option<DateTime<Utc>>,
    deployment_owner: Option<String>,
    deployment_name: Option<String>,
    deployment_received_at: Option<DateTime<Utc>>,
    #[sqlx(flatten)]
    monitoring: CurrentSetting,
    #[sqlx(flatten)]
    administration: ViewerAdministration,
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
        let (state, overdue_step) = status(
            stale(self.completed_at, self.now, config),
            latest_check.as_ref(),
            head.as_ref(),
            pending_age_seconds,
            config,
        );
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
                .map(|(outcome, Json(reasons))| PolicySummary { outcome, reasons }),
            policy_next: self
                .policy_next_date
                .zip(self.policy_next_outcome)
                .zip(self.policy_next_reasons)
                .map(|((date, outcome), Json(reasons))| PolicyChange {
                    date,
                    outcome,
                    reasons,
                }),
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
            monitoring: self.monitoring,
            administration: self.administration,
        }
    }
}

fn status(
    stale: bool,
    latest_check: Option<&CheckVerdict>,
    head: Option<&ObservedHead>,
    pending_age_seconds: Option<i64>,
    config: &OverviewConfig,
) -> (RepositoryState, Option<usize>) {
    match (latest_check, head, pending_age_seconds) {
        _ if stale => (RepositoryState::Unknown, None),
        (None, _, _) => (RepositoryState::NeverIntegrated, None),
        (_, None, _) => (RepositoryState::Unknown, None),
        (_, Some(head), _) if head.direct_evidence => (RepositoryState::Current, None),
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

pub(crate) async fn read(
    pool: &PgPool,
    config: &OverviewConfig,
    include_archived: bool,
    visible: Visibility,
    filter: Option<&AssignmentFilter>,
) -> Result<RepositoryOverview, sqlx::Error> {
    let rows: Vec<RepositoryFacts> = match filter {
        None => {
            sqlx::query_as(concat!(
                "with visible as (",
                visible_repositories_sql!("$2", "$3"),
                "), ",
                include_str!("repository_overview.sql")
            ))
            .bind(include_archived)
            .bind(visible.viewer)
            .bind(visible.max_age_seconds)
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
                     where (s.policy_source, s.policy_path, s.policy_ref, s.assignment) = ($4, $5, $6, $7)
                       and s.repository in (select repository from viewable)
                 ), selected as (
                     select $4::text as policy_source, $5::text as policy_path,
                            $6::text as policy_ref, $7::integer as assignment
                 ), ",
                include_str!("policy_assignment_state.sql"),
                ", ",
                include_str!("policy_outcome.sql"),
                ", visible as (
                     select repository from evaluated where outcome = $8
                     union
                     select repository from assignment_stages where $8::text is null
                 ), ",
                include_str!("repository_overview.sql")
            ))
            .bind(include_archived)
            .bind(visible.viewer)
            .bind(visible.max_age_seconds)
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
