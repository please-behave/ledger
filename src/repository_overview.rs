use crate::config::OverviewConfig;
use crate::database;
use crate::overview_details::{self, FailingSets, Named};
use crate::policy_changes::{self, PolicyChange as LaterChange};
use crate::repository_conditions::{self, Conditions, Facts};
use crate::repository_identity::RepositoryIdentity;
use crate::repository_selection::{SelectionFilters, repository_selection_sql};
use crate::viewer_access::{Visibility, unverified_repositories_sql, visible_repositories_sql};
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{
    FromRow, PgConnection, PgPool, Postgres, postgres::PgArguments, query::QueryAs, types::Json,
};
use std::collections::HashMap;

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
    #[serde(skip)]
    identity: i64,
    repository: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    repository_id: Option<String>,
    platform: Option<String>,
    managed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unverified: bool,
    archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    deleted_at: Option<DateTime<Utc>>,
    state: RepositoryState,
    status_token: &'static str,
    heartbeat_completed_at: Option<DateTime<Utc>>,
    latest_check: Option<CheckVerdict>,
    head: Option<ObservedHead>,
    policy: Option<PolicySummary>,
    policy_next: Option<PolicyChange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_changes: Option<Vec<LaterChange>>,
    properties_coverage: Option<String>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    conditions: Option<Conditions>,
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
    failed_rules: Named,
}

#[derive(Serialize)]
struct ObservedHead {
    branch: String,
    commit: String,
    committed_at: DateTime<Utc>,
    observed_at: DateTime<Utc>,
    direct_evidence: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    verdict: Option<Value>,
}

#[derive(Serialize)]
struct PolicySummary {
    outcome: String,
    reasons: Vec<PolicyReason>,
    unmet_since: Option<DateTime<Utc>>,
}

impl PolicySummary {
    fn unmet(&self) -> bool {
        self.reasons
            .iter()
            .any(|reason| matches!(reason.outcome.as_str(), "missing" | "outdated" | "failing"))
    }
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
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    members: Option<Named>,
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
    repository_id: i64,
    repository: String,
    name_reused: bool,
    platform: Option<String>,
    archived: bool,
    deleted_at: Option<DateTime<Utc>>,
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
    properties_coverage: Option<String>,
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
                failed_rules: Named::none(),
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
                    verdict: None,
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
        let policy =
            self.policy_outcome
                .zip(self.policy_reasons)
                .map(|(outcome, Json(reasons))| PolicySummary {
                    outcome,
                    reasons,
                    unmet_since: self.policy_unmet_since,
                });
        // An archived, deleted or unverified repository takes part in no state.
        let present = !self.archived && self.deleted_at.is_none() && self.platform.is_some();
        let conditions = present.then(|| {
            repository_conditions::conditions(Facts {
                state: state.name(),
                has_head: head.is_some(),
                overall: latest_check.as_ref().map(|check| check.overall.as_str()),
                unmet: policy.as_ref().is_some_and(PolicySummary::unmet),
                unmet_since: self.policy_unmet_since,
                since,
            })
        });
        RepositoryEntry {
            identity: self.repository_id,
            repository: self.repository,
            repository_id: self.name_reused.then(|| self.repository_id.to_string()),
            managed: self.platform.is_some(),
            unverified: self.platform.is_none(),
            archived: self.archived,
            deleted_at: self.deleted_at,
            platform: self.platform,
            state,
            status_token: state.token(),
            heartbeat_completed_at: self.completed_at,
            latest_check,
            head,
            policy,
            policy_next: self
                .policy_next_date
                .zip(self.policy_next_outcome)
                .zip(self.policy_next_reasons)
                .map(|((date, outcome), Json(reasons))| PolicyChange {
                    date,
                    outcome,
                    reasons,
                }),
            policy_changes: None,
            properties_coverage: self.properties_coverage,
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
            conditions,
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
    pub repository_id: i64,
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
    pub source: RepositoryIdentity,
    pub path: String,
    pub reference: String,
    pub position: i32,
    pub outcome: Option<String>,
}

// The CTE `filtered` of the visible repositories that the class ($4 to $7) and property ($8, $9)
// filters select, which `repository_overview.sql` reads when a filter is given.
macro_rules! selection_filtered {
    ($viewable:literal) => {
        concat!(
            "filtered as (select repository_id from visible where ",
            repository_selection_sql!(
                $viewable,
                "repository_id",
                "$4",
                "$5",
                "$6",
                "$7",
                "$8",
                "$9"
            ),
            "), "
        )
    };
}

/// What the overview adds to each entry on request.
#[derive(Clone, Copy)]
pub(crate) struct Additions {
    pub verdict: bool,
    pub policy_changes: bool,
}

/// Names the failed rules of each latest check and the members of each failing Rule Set.
async fn name_failures(
    connection: &mut PgConnection,
    entries: &mut [RepositoryEntry],
) -> Result<(), sqlx::Error> {
    let checks: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.latest_check.as_ref())
        .map(|check| check.id.clone())
        .collect();
    let mut failed_rules = overview_details::failed_rules(connection, &checks).await?;
    let mut failing = FailingSets::default();
    for entry in entries.iter() {
        for reason in entry.policy.iter().flat_map(|policy| &policy.reasons) {
            if reason.outcome == "failing" {
                let set = &reason.set;
                failing.push(entry.identity, &set.source, &set.path, &set.id);
            }
        }
    }
    let mut members = failing.members(connection).await?;
    let mut position = 0;
    for entry in entries {
        if let Some(check) = &mut entry.latest_check
            && let Some(named) = failed_rules.remove(&check.id)
        {
            check.failed_rules = named;
        }
        for reason in entry
            .policy
            .iter_mut()
            .flat_map(|policy| &mut policy.reasons)
        {
            if reason.outcome == "failing" {
                position += 1;
                reason.members = Some(members.remove(&position).unwrap_or_else(Named::none));
            }
        }
    }
    Ok(())
}

/// Lists every later change of the requirements of each entry.
async fn list_policy_changes(
    connection: &mut PgConnection,
    entries: &mut [RepositoryEntry],
) -> Result<(), sqlx::Error> {
    let repositories: Vec<i64> = entries
        .iter()
        .filter(|entry| entry.policy_next.is_some())
        .map(|entry| entry.identity)
        .collect();
    let mut changes: HashMap<i64, Vec<LaterChange>> = HashMap::new();
    for change in policy_changes::all(connection, &repositories).await? {
        changes
            .entry(change.repository_id)
            .or_default()
            .push(change);
    }
    for entry in entries {
        entry.policy_changes = Some(changes.remove(&entry.identity).unwrap_or_default());
    }
    Ok(())
}

/// The commits whose verdicts one statement evaluates: its cost per commit grows with their number.
const VERDICT_BATCH: usize = 250;

/// States the verdict that the observed head of each entry would get today.
async fn state_head_verdicts(
    connection: &mut PgConnection,
    entries: &mut [RepositoryEntry],
    visible: Visibility,
) -> Result<(), sqlx::Error> {
    let today = database::today(&mut *connection).await?;
    let commits: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let head = entry.head.as_ref()?;
            Some((entry.identity, head.commit.clone(), today))
        })
        .collect();
    let mut verdicts = Vec::with_capacity(commits.len());
    for batch in commits.chunks(VERDICT_BATCH) {
        verdicts.extend(database::verdicts(&mut *connection, batch, false, visible).await?);
    }
    let heads = entries.iter_mut().filter_map(|entry| entry.head.as_mut());
    for (head, verdict) in heads.zip(verdicts) {
        head.verdict = Some(verdict);
    }
    Ok(())
}

/// The repositories that a read lists besides the present ones that are not archived.
#[derive(Clone, Copy)]
pub(crate) struct Included {
    pub(crate) archived: bool,
    pub(crate) deleted: bool,
    pub(crate) unverified: bool,
}

/// Binds the parameters $1 to $10, which the statements of both reads share.
fn bind_shared<'q>(
    query: QueryAs<'q, Postgres, RepositoryFacts, PgArguments>,
    included: Included,
    visible: Visibility,
    selection: &'q SelectionFilters,
) -> QueryAs<'q, Postgres, RepositoryFacts, PgArguments> {
    let query = query
        .bind(included.archived)
        .bind(visible.viewer)
        .bind(visible.max_age_seconds);
    selection
        .parameters()
        .into_iter()
        .fold(query, QueryAs::bind)
        .bind(included.deleted)
}

pub(crate) async fn read(
    pool: &PgPool,
    config: &OverviewConfig,
    included: Included,
    visible: Visibility,
    filter: Option<&AssignmentFilter>,
    selection: &SelectionFilters,
    additions: Additions,
) -> Result<RepositoryOverview, sqlx::Error> {
    // One snapshot for the entries and what is added to them.
    let mut transaction = pool
        .begin_with("begin isolation level repeatable read, read only")
        .await?;
    let rows: Vec<RepositoryFacts> = match filter {
        None => {
            bind_shared(
                sqlx::query_as(concat!(
                    "with visible as (",
                    visible_repositories_sql!("$2", "$3"),
                    "), unverified as (
                     select repository_id from (",
                    unverified_repositories_sql!("$2", "$3"),
                    ") as own where $11 and $4::text is null and $8::text is null
                 ), ",
                    selection_filtered!("visible"),
                    include_str!("repository_overview.sql")
                )),
                included,
                visible,
                selection,
            )
            .bind(included.unverified)
            .fetch_all(&mut *transaction)
            .await?
        }
        // The repositories of the assignment replace the visible ones, so the rest of the
        // statement is the one of the unfiltered read. No policy applies to an unverified one.
        Some(filter) => {
            bind_shared(
                sqlx::query_as(concat!(
                    "with viewable as (",
                    visible_repositories_sql!("$2", "$3"),
                    "), assignment_stages as materialized (
                     -- One assignment of all visible repositories: a scan keeps only its stages.
                     select s.*
                     from repository_policy_requirement_stages as s
                     join repository_inventory as i on i.repository_id = s.repository_id
                     where s.assignment = $14
                       and (i.platform, i.host, i.owner, s.policy_state) in (
                           select b.platform, b.host, b.owner, p.id
                           from (
                               select distinct on (platform, host, owner, repository_id)
                                      platform, host, owner, repository_id, source
                               from policy_binding_events
                               where event = 'bound' and (path, ref) = ($12, $13)
                               order by platform, host, owner, repository_id, id desc
                           ) as b
                           join policy_states as p
                             on (p.repository_id, p.path, p.ref) = (b.repository_id, $12, $13)
                           where policy_source_named(
                               $11, b.repository_id, b.source,
                               b.repository_id in (select repository_id from viewable)))
                       and s.repository_id in (select repository_id from viewable)
                 ), ",
                    include_str!("policy_assignment_state.sql"),
                    ", ",
                    include_str!("policy_outcome.sql"),
                    ", visible as (
                     select repository_id from evaluated where outcome = $15
                     union
                     select repository_id from assignment_stages where $15::text is null
                 ), unverified as (
                     select null::bigint as repository_id where false
                 ), ",
                    selection_filtered!("viewable"),
                    include_str!("repository_overview.sql")
                )),
                included,
                visible,
                selection,
            )
            .bind(&filter.source)
            .bind(&filter.path)
            .bind(&filter.reference)
            .bind(filter.position)
            .bind(&filter.outcome)
            .fetch_all(&mut *transaction)
            .await?
        }
    };
    let oldest_sync = rows
        .iter()
        .filter(|facts| !facts.archived && facts.deleted_at.is_none())
        .filter_map(|facts| facts.completed_at)
        .min();
    let heartbeat = Heartbeat {
        completed_at: oldest_sync,
        // Without a covering heartbeat the summary is stale at any time.
        stale: rows
            .first()
            .is_none_or(|facts| stale(oldest_sync, facts.now, config)),
    };
    let mut repositories: Vec<_> = rows.into_iter().map(|facts| facts.entry(config)).collect();
    name_failures(&mut transaction, &mut repositories).await?;
    if additions.policy_changes {
        list_policy_changes(&mut transaction, &mut repositories).await?;
    }
    if additions.verdict {
        state_head_verdicts(&mut transaction, &mut repositories, visible).await?;
    }
    transaction.commit().await?;
    Ok(RepositoryOverview {
        heartbeat,
        repositories,
    })
}
