use crate::attestation::{Envelope, valid_commit, valid_rule_identity, valid_version};
use crate::commit_link::CommitLink;
use crate::config::{OverviewConfig, PolicyLimits, ViewerConfig};
use crate::database;
use crate::delivery::Stored;
use crate::deployment_fact::{DeploymentFact, DeploymentOutcome};
use crate::platform_facts::PlatformSync;
use crate::policies_as_of;
use crate::policy_bindings::{
    self, Action as BindingAction, BindingRequest, Outcome as BindingOutcome,
};
use crate::policy_evaluation;
use crate::policy_registration::{PolicyRequest, PolicySource};
use crate::policy_summary;
use crate::push::Push;
use crate::registration::{JsonObject, Outcome, OutcomeKind, RegistrationRequest};
use crate::release_fact::{ReleaseFact, valid_release_key_part};
use crate::reports::{self, Period, RuleKey, Scope};
use crate::repository_identity::RepositoryIdentity;
use crate::repository_monitoring::{
    self, MonitoringAction, MonitoringEvent, MonitoringOutcome, MonitoringRequest,
};
use crate::repository_overview::{self, Additions, AssignmentFilter, Included, RepositoryOverview};
use crate::repository_selection::{ClassFilter, PropertyFilter, SelectionFilters};
use crate::rule_set_registration::{RuleSetRequest, SetOutcome};
use crate::target_registration::{TargetOutcome, TargetRequest};
use crate::viewer_access::{self, Visibility};
use axum::body::Bytes;
use axum::extract::{
    DefaultBodyLimit, FromRequestParts, MatchedPath, Path, Query, RawQuery, Request, State,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router, serve};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Instant;
use tokio::net::TcpListener;
use tokio::signal;
use tracing::Instrument;
use uuid::Uuid;

const VIEWER_HEADER: &str = "x-viewer-id";
const REQUEST_ID_HEADER: &str = "x-request-id";
const HYPHENATED_UUID_LENGTH: usize = 36;
const DEFAULT_PAGE_SIZE: i64 = 100;
const MAX_PAGE_SIZE: i64 = 200;
const MAX_INGEST_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_PLATFORM_SYNC_BYTES: usize = 16 * 1024 * 1024;

pub fn router(pool: PgPool) -> Router {
    router_with_overview_config(pool, OverviewConfig::default())
}

pub fn router_with_overview_config(pool: PgPool, config: OverviewConfig) -> Router {
    router_with_config(pool, config, ViewerConfig::default())
}

pub fn router_with_config(pool: PgPool, config: OverviewConfig, viewer: ViewerConfig) -> Router {
    router_with_policy_limits(pool, config, viewer, PolicyLimits::default())
}

fn router_with_policy_limits(
    pool: PgPool,
    config: OverviewConfig,
    viewer: ViewerConfig,
    limits: PolicyLimits,
) -> Router {
    Router::new()
        .route("/v1/attestations", get(history))
        .route("/v1/attestations/count", get(history_count))
        .route("/v1/attestations/latest", get(latest))
        .route("/v1/attestations/newest-by-point", get(newest_by_point))
        .route("/v1/attestations/{id}", get(read))
        .route("/v1/commits/detail", get(commit_detail))
        .route("/v1/commits/pushes", get(commit_pushes))
        .route("/v1/repositories/commit-evidence", get(commit_evidence))
        .route("/v1/repositories/commit-verdict", get(commit_verdict))
        .route("/v1/repositories/policy", get(repository_policy))
        .route(
            "/v1/repositories/monitoring-history",
            get(monitoring_history),
        )
        .route("/v1/repositories/overview", get(repository_overview))
        .route("/v1/releases", get(release_history))
        .route("/v1/releases/latest", get(latest_releases))
        .route("/v1/releases/detail", get(release_detail))
        .route("/v1/reports/releases", get(releases_report))
        .route("/v1/reports/deployments", get(deployments_report))
        .route(
            "/v1/reports/rule-set-versions",
            get(rule_set_versions_report),
        )
        .route("/v1/reports/state-changes", get(state_changes_report))
        .route("/v1/deployments", get(deployments))
        .route("/v1/rules", get(rules))
        .route("/v1/rules/detail", get(rule_detail))
        .route("/v1/rules/failures", get(rule_failures))
        .route("/v1/rules/usage", get(rule_usage))
        .route("/v1/viewer/access", get(viewer_access))
        .route("/v1/rule-sets", get(rule_sets))
        .route("/v1/rule-sets/detail", get(rule_set_detail))
        .route("/v1/rule-sets/compliance", get(rule_set_compliance))
        .route("/v1/policy-registrations", get(policy_registrations))
        .route("/v1/policy-registrations/detail", get(policy_registration))
        .route("/v1/policy-bindings", get(policy_bindings))
        .route("/v1/policy-bindings/summary", get(policy_summary))
        .route("/v1/policy-bindings/as-of", get(policies_as_of))
        .route("/v1/reports/compliance", get(compliance_report))
        .route("/v1/reports/violations", get(violations_report))
        .route("/v1/reports/exemptions", get(exemptions_report))
        .route("/v1/reports/point-in-time", get(point_in_time_report))
        .route(
            "/v1/reports/rule-effectiveness",
            get(rule_effectiveness_report),
        )
        .route("/v1/reports/hook-friction", get(hook_friction_report))
        .route("/v1/reports/hook-coverage", get(hook_coverage_report))
        .route(
            "/v1/repositories/completed-rule-sets",
            get(completed_rule_sets),
        )
        .route_layer(middleware::from_fn(require_viewer))
        .route("/v1/attestations", post(ingest))
        .route(
            "/v1/commit-links",
            post(record_commit_link).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route(
            "/v1/pushes",
            post(record_push).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route(
            "/v1/rule-registrations",
            post(register).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route(
            "/v1/rule-set-registrations",
            post(register_sets).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route(
            "/v1/policy-registrations",
            post(register_policies).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route("/v1/policy-bindings", post(change_policy_binding))
        .route(UNBIND_ROUTE, post(change_policy_binding))
        .route(
            "/v1/target-registrations",
            post(register_targets).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route(
            "/v1/facts/releases",
            post(record_release).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route(
            "/v1/facts/deployments",
            post(record_deployment).layer(DefaultBodyLimit::max(MAX_INGEST_BODY_BYTES)),
        )
        .route(
            "/v1/facts/platform-syncs",
            post(record_platform_sync).layer(DefaultBodyLimit::max(MAX_PLATFORM_SYNC_BYTES)),
        )
        .route(
            "/v1/repositories/monitoring",
            post(set_repository_monitoring),
        )
        .route(
            "/v1/repositories/monitoring/clear",
            post(clear_repository_monitoring),
        )
        .route_layer(middleware::from_fn(log_request))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(pool)
        .layer(Extension(viewer))
        .layer(Extension(limits))
        .layer(Extension(config))
}

#[derive(Clone, Copy)]
struct Viewer(i64);

impl Viewer {
    fn parse(value: &str) -> Option<Self> {
        let canonical = value.bytes().all(|byte| byte.is_ascii_digit()) && !value.starts_with('0');
        canonical.then(|| value.parse().ok()).flatten().map(Self)
    }
}

async fn require_viewer(mut request: Request, next: Next) -> Result<Response, StatusCode> {
    let mut values = request.headers().get_all(VIEWER_HEADER).iter();
    let viewer = match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok().and_then(Viewer::parse),
        _ => None,
    };
    request
        .extensions_mut()
        .insert(viewer.ok_or(StatusCode::BAD_REQUEST)?);
    Ok(next.run(request).await)
}

/// The viewer of the request, whose reads are limited to the repositories they may see.
struct Visible(Visibility);

impl FromRequestParts<PgPool> for Visible {
    type Rejection = StatusCode;

    fn from_request_parts(
        parts: &mut Parts,
        _pool: &PgPool,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> {
        let (Some(Viewer(viewer)), Some(config)) = (
            parts.extensions.get::<Viewer>().copied(),
            parts.extensions.get::<ViewerConfig>(),
        ) else {
            return std::future::ready(Err(StatusCode::INTERNAL_SERVER_ERROR));
        };
        std::future::ready(Ok(Self(Visibility::new(viewer, config.access_max_age))))
    }
}

fn request_id(headers: &HeaderMap) -> String {
    let mut values = headers.get_all(REQUEST_ID_HEADER).iter();
    let supplied = match (values.next(), values.next()) {
        (Some(value), None) => value
            .to_str()
            .ok()
            .filter(|value| is_hyphenated_uuid(value)),
        _ => None,
    };
    supplied.map_or_else(|| Uuid::now_v7().to_string(), str::to_owned)
}

fn is_hyphenated_uuid(value: &str) -> bool {
    value.len() == HYPHENATED_UUID_LENGTH && Uuid::try_parse(value).is_ok()
}

async fn log_request(path: MatchedPath, request: Request, next: Next) -> Response {
    // An error-level span stays enabled when LEDGER_LOG drops info, so the error lines of a
    // request keep its request ID.
    let span = tracing::error_span!("request", request_id = request_id(request.headers()));
    let message = if matches!(*request.method(), Method::GET | Method::HEAD) {
        "read request"
    } else {
        "write request"
    };
    async move {
        let start = Instant::now();
        let response = next.run(request).await;
        let route = path.as_str();
        let status = response.status().as_u16();
        let duration_ms = start.elapsed().as_secs_f64() * 1_000.0;
        if response.status().is_server_error() {
            tracing::error!(route, status, duration_ms, "{message}");
        } else {
            tracing::info!(route, status, duration_ms, "{message}");
        }
        response
    }
    .instrument(span)
    .await
}

pub async fn run(listener: TcpListener, pool: PgPool) -> std::io::Result<()> {
    run_with_overview_config(listener, pool, OverviewConfig::default()).await
}

pub async fn run_with_overview_config(
    listener: TcpListener,
    pool: PgPool,
    config: OverviewConfig,
) -> std::io::Result<()> {
    run_with_config(listener, pool, config, ViewerConfig::default()).await
}

pub async fn run_with_config(
    listener: TcpListener,
    pool: PgPool,
    config: OverviewConfig,
    viewer: ViewerConfig,
) -> std::io::Result<()> {
    run_with_policy_limits(listener, pool, config, viewer, PolicyLimits::default()).await
}

pub async fn run_with_policy_limits(
    listener: TcpListener,
    pool: PgPool,
    config: OverviewConfig,
    viewer: ViewerConfig,
    limits: PolicyLimits,
) -> std::io::Result<()> {
    serve(
        listener,
        router_with_policy_limits(pool, config, viewer, limits),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
}

async fn healthz() -> StatusCode {
    StatusCode::OK
}

async fn readyz(State(pool): State<PgPool>) -> StatusCode {
    if database::schema_ready(&pool).await {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn ingest(
    State(pool): State<PgPool>,
    Extension(config): Extension<OverviewConfig>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let document: Value = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let envelope = Envelope::deserialize(&document).map_err(|_| StatusCode::BAD_REQUEST)?;
    match database::append_attestation(&pool, &envelope, &document, &config).await {
        Ok(Stored::New(id)) => Ok((StatusCode::CREATED, Json(json!({ "id": id.to_string() })))),
        Ok(Stored::Repeated(id)) => Ok((StatusCode::OK, Json(json!({ "id": id.to_string() })))),
        Err(error) => Err(storage_failure(&error)),
    }
}

async fn record_commit_link(
    State(pool): State<PgPool>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let link = CommitLink::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    database::append_commit_links(&pool, link)
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot store commit links");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(StatusCode::CREATED)
}

async fn record_push(State(pool): State<PgPool>, body: Bytes) -> Result<StatusCode, StatusCode> {
    let push = Push::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    match database::append_push(&pool, push).await {
        Ok(Stored::New(())) => Ok(StatusCode::CREATED),
        Ok(Stored::Repeated(())) => Ok(StatusCode::OK),
        Err(error) => {
            tracing::error!(%error, "cannot store the push record");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn record_release(
    State(pool): State<PgPool>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let fact = ReleaseFact::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let outcome = database::record_release(&pool, &fact)
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot store the release fact");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let status = match outcome {
        OutcomeKind::Created => StatusCode::CREATED,
        OutcomeKind::Unchanged => StatusCode::OK,
        OutcomeKind::Conflict => StatusCode::CONFLICT,
    };
    Ok((status, Json(json!({ "outcome": outcome }))))
}

async fn record_deployment(
    State(pool): State<PgPool>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let fact = DeploymentFact::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let outcome = database::record_deployment(&pool, &fact)
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot store the deployment fact");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::BAD_REQUEST)?;
    let status = match outcome {
        DeploymentOutcome::Created => StatusCode::CREATED,
        DeploymentOutcome::Unchanged => StatusCode::OK,
    };
    Ok((status, Json(json!({ "outcome": outcome }))))
}

async fn record_platform_sync(
    State(pool): State<PgPool>,
    Extension(config): Extension<OverviewConfig>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let sync = PlatformSync::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    sync.store(&pool, &config).await.map_err(|error| {
        tracing::error!(%error, "cannot store the platform sync");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_repository_monitoring(
    State(pool): State<PgPool>,
    Extension(config): Extension<ViewerConfig>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    change_repository_monitoring(&pool, &config, &body, MonitoringAction::Set).await
}

async fn clear_repository_monitoring(
    State(pool): State<PgPool>,
    Extension(config): Extension<ViewerConfig>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    change_repository_monitoring(&pool, &config, &body, MonitoringAction::Clear).await
}

async fn change_repository_monitoring(
    pool: &PgPool,
    config: &ViewerConfig,
    body: &[u8],
    action: MonitoringAction,
) -> Result<StatusCode, StatusCode> {
    let request = MonitoringRequest::parse(body, action).map_err(|_| StatusCode::BAD_REQUEST)?;
    let outcome = request
        .store(pool, config.access_max_age)
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot change repository monitoring");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    match outcome {
        MonitoringOutcome::Stored => Ok(StatusCode::NO_CONTENT),
        MonitoringOutcome::UnknownRepository => Err(StatusCode::NOT_FOUND),
        MonitoringOutcome::NotAdministrator => Err(StatusCode::FORBIDDEN),
    }
}

#[derive(serde::Serialize)]
struct RegistrationReceipt<T> {
    outcomes: Vec<T>,
}

async fn register(
    State(pool): State<PgPool>,
    Extension(overview): Extension<OverviewConfig>,
    body: Bytes,
) -> Result<Json<RegistrationReceipt<Outcome>>, StatusCode> {
    let (request, digests) =
        RegistrationRequest::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut outcomes = Vec::with_capacity(digests.len());
    for (rule, digest) in request.rules.iter().zip(digests) {
        let outcome = database::register_rule(
            &pool,
            &request.sender,
            &request.commit,
            rule,
            digest,
            &overview,
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot store the rule registration");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        outcomes.push(outcome);
    }
    Ok(Json(RegistrationReceipt { outcomes }))
}

async fn register_sets(
    State(pool): State<PgPool>,
    body: Bytes,
) -> Result<Json<RegistrationReceipt<SetOutcome>>, StatusCode> {
    let (request, digests) = RuleSetRequest::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut outcomes = Vec::with_capacity(request.sets.len());
    for (set, digest) in request.sets.iter().zip(digests) {
        let outcome = database::register_set(&pool, &request.sender, &request.commit, set, digest)
            .await
            .map_err(|error| {
                tracing::error!(%error, "cannot store the Rule Set registration");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        outcomes.push(outcome);
    }
    Ok(Json(RegistrationReceipt { outcomes }))
}

async fn register_policies(
    State(pool): State<PgPool>,
    Extension(limits): Extension<PolicyLimits>,
    Extension(overview): Extension<OverviewConfig>,
    body: Bytes,
) -> Result<Json<RegistrationReceipt<Outcome>>, StatusCode> {
    let (request, digests) =
        PolicyRequest::parse(&body, &limits).map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut outcomes = Vec::with_capacity(digests.len());
    for (policy, digest) in request.policies.iter().zip(digests) {
        let outcome = database::register_policy(
            &pool,
            &request.sender,
            &request.branch_ref,
            policy,
            digest,
            &overview,
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot store the policy registration");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        outcomes.push(outcome);
    }
    Ok(Json(RegistrationReceipt { outcomes }))
}

impl FromRequestParts<PgPool> for PolicySource {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, pool: &PgPool) -> Result<Self, Self::Rejection> {
        let Query(source) = Query::<Self>::from_request_parts(parts, pool)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        let valid = source.is_valid().map_err(|error| {
            tracing::error!(%error, "cannot validate the policy source");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        valid.then_some(source).ok_or(StatusCode::BAD_REQUEST)
    }
}

async fn policy_registrations(
    State(pool): State<PgPool>,
    source: PolicySource,
    visible: Visible,
) -> Result<Json<Value>, StatusCode> {
    let registrations = if visible
        .0
        .includes(&pool, &source.source)
        .await
        .map_err(|error| read_failure(&error))?
    {
        database::policy_registrations(&pool, &source)
            .await
            .map_err(|error| read_failure(&error))?
    } else {
        Vec::new()
    };
    let current = registrations
        .iter()
        .find(|state| state.became_current)
        .map(|state| &state.registration);
    Ok(Json(json!({
        "current": current,
        "registrations": registrations
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyStateQuery {
    source: String,
    path: String,
    #[serde(rename = "ref")]
    branch_ref: String,
    registration: String,
}

impl PolicyStateQuery {
    fn registration_id(registration: &str) -> Option<i64> {
        registration
            .parse()
            .ok()
            .filter(|id| *id > 0 && registration.bytes().all(|byte| byte.is_ascii_digit()))
            .filter(|_| !registration.starts_with('0'))
    }
}

async fn policy_registration(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<PolicyStateQuery>,
) -> Result<Json<database::PolicyRegistration>, StatusCode> {
    let source = PolicySource {
        source: query.source,
        path: query.path,
        branch_ref: query.branch_ref,
    };
    let valid = source.is_valid().map_err(|error| {
        tracing::error!(%error, "cannot validate the policy source");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let registration = PolicyStateQuery::registration_id(&query.registration)
        .filter(|_| valid)
        .ok_or(StatusCode::BAD_REQUEST)?;
    if !visible
        .0
        .includes(&pool, &source.source)
        .await
        .map_err(|error| read_failure(&error))?
    {
        return Err(StatusCode::NOT_FOUND);
    }
    database::policy_registration(&pool, &source, registration)
        .await
        .map_err(|error| read_failure(&error))?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

const UNBIND_ROUTE: &str = "/v1/policy-bindings/remove";

async fn change_policy_binding(
    State(pool): State<PgPool>,
    route: MatchedPath,
    Extension(config): Extension<ViewerConfig>,
    Extension(limits): Extension<PolicyLimits>,
    Extension(overview): Extension<OverviewConfig>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let action = if route.as_str() == UNBIND_ROUTE {
        BindingAction::Unbind
    } else {
        BindingAction::Bind
    };
    let request = BindingRequest::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let outcome = request
        .store(
            &pool,
            action,
            config.access_max_age,
            limits.bindings_per_owner,
            &overview,
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot change the policy binding");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    match outcome {
        BindingOutcome::Accepted => Ok(StatusCode::NO_CONTENT),
        BindingOutcome::NotAdministrator => Err(StatusCode::FORBIDDEN),
        BindingOutcome::LimitReached => Err(StatusCode::CONFLICT),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingPage {
    platform: String,
    host: RepositoryIdentity,
    owner: RepositoryIdentity,
    limit: Option<i64>,
    before: Option<String>,
}

async fn policy_bindings(
    State(pool): State<PgPool>,
    Extension(config): Extension<ViewerConfig>,
    Extension(Viewer(viewer)): Extension<Viewer>,
    Query(page): Query<BindingPage>,
) -> Result<Json<policy_bindings::PolicyBindings>, StatusCode> {
    let limit = page_limit(page.limit)?;
    let before = page
        .before
        .map(|before| {
            Viewer::parse(&before)
                .map(|id| id.0)
                .ok_or(StatusCode::BAD_REQUEST)
        })
        .transpose()?;
    let owner = policy_bindings::Owner {
        platform: page.platform,
        host: page.host,
        name: page.owner,
    };
    match owner.is_valid() {
        Ok(true) => {}
        Ok(false) => return Err(StatusCode::BAD_REQUEST),
        Err(error) => {
            tracing::error!(%error, "cannot validate the policy binding owner");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    policy_bindings::read(&pool, &owner, viewer, config.access_max_age, limit, before)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerQuery {
    platform: String,
    host: RepositoryIdentity,
    owner: RepositoryIdentity,
}

async fn policy_summary(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<OwnerQuery>,
) -> Result<Json<Value>, StatusCode> {
    let owner = policy_bindings::Owner {
        platform: query.platform,
        host: query.host,
        name: query.owner,
    };
    match owner.is_valid() {
        Ok(true) => {}
        Ok(false) => return Err(StatusCode::BAD_REQUEST),
        Err(error) => {
            tracing::error!(%error, "cannot validate the policy summary owner");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    let policies = policy_summary::read(&pool, &owner, visible.0)
        .await
        .map_err(|error| read_failure(&error))?;
    Ok(Json(json!({ "policies": policies })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerDayQuery {
    platform: String,
    host: RepositoryIdentity,
    owner: RepositoryIdentity,
    date: String,
}

async fn policies_as_of(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<OwnerDayQuery>,
) -> Result<Json<Value>, StatusCode> {
    let day = report_date(&query.date)?;
    let owner = policy_bindings::Owner {
        platform: query.platform,
        host: query.host,
        name: query.owner,
    };
    match owner.is_valid() {
        Ok(true) => {}
        Ok(false) => return Err(StatusCode::BAD_REQUEST),
        Err(error) => {
            tracing::error!(%error, "cannot validate the owner of the policies as of a day");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }
    not_after_today(&pool, day).await?;
    policies_as_of::read(&pool, &owner, day, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn register_targets(
    State(pool): State<PgPool>,
    body: Bytes,
) -> Result<Json<RegistrationReceipt<TargetOutcome>>, StatusCode> {
    let request = TargetRequest::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let outcomes = database::register_targets(&pool, request)
        .await
        .map_err(|error| {
            tracing::error!(%error, "cannot store the deployment target registrations");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    Ok(Json(RegistrationReceipt { outcomes }))
}

async fn latest(
    State(pool): State<PgPool>,
    visible: Visible,
) -> Result<Json<Vec<database::Summary>>, StatusCode> {
    database::latest_attestations(&pool, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn newest_by_point(
    State(pool): State<PgPool>,
    visible: Visible,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<database::Summary>>, StatusCode> {
    let repository = repository_parameter(query.as_deref()).ok_or(StatusCode::BAD_REQUEST)?;
    database::newest_per_execution_point(&pool, &repository, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

fn repository_parameter(query: Option<&str>) -> Option<RepositoryIdentity> {
    let mut pairs = form_urlencoded::parse(query?.as_bytes());
    let (name, identity) = pairs.next()?;
    (name == "repository"
        && pairs.next().is_none()
        && !identity.is_empty()
        && !identity.contains('\0'))
    .then(|| RepositoryIdentity::new(&identity))
}

struct HistoryPage {
    limit: Option<i64>,
    before: Option<Uuid>,
    filters: database::HistoryFilters,
}

impl HistoryPage {
    fn parse(query: Option<&str>) -> Option<Self> {
        let (mut limit, mut before, mut repository) = (None, None, None);
        let mut filters = database::HistoryFilters::default();
        let mut rule = std::collections::BTreeMap::new();
        let mut scope = std::collections::BTreeMap::new();
        for pair in query
            .unwrap_or_default()
            .split('&')
            .filter(|pair| !pair.is_empty())
        {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            match name {
                "limit" if limit.is_none() => limit = Some(value.parse::<i64>().ok()?),
                "before" if before.is_none() => before = Some(value.parse::<Uuid>().ok()?),
                "repository" if repository.is_none() => {
                    let (_, identity) = form_urlencoded::parse(pair.as_bytes()).next()?;
                    if identity.is_empty() || identity.contains('\0') {
                        return None;
                    }
                    repository = Some(RepositoryIdentity::new(&identity));
                }
                "sender" => filters
                    .senders
                    .push(filter_value(pair, filters.senders.len())?),
                "overall" => {
                    let status = filter_value(pair, filters.overall.len())?;
                    if !matches!(status.as_str(), "PASS" | "FAIL" | "ERROR") {
                        return None;
                    }
                    filters.overall.push(status);
                }
                "execution_point" => filters
                    .execution_points
                    .push(filter_value(pair, filters.execution_points.len())?),
                "context" => filters
                    .contexts
                    .push(filter_value(pair, filters.contexts.len())?),
                "q" => {
                    let search = filter_value(pair, filters.search_terms.len())?;
                    filters.search_terms.push(search_terms(&search)?);
                }
                "rule_source" | "rule_path" | "rule_id" | "rule_version" | "rule_status" => {
                    let (name, value) = form_urlencoded::parse(pair.as_bytes()).next()?;
                    if rule.insert(name.into_owned(), value.into_owned()).is_some() {
                        return None;
                    }
                }
                "platform" | "host" | "owner" | "mine" | "from" | "to" => {
                    let (name, value) = form_urlencoded::parse(pair.as_bytes()).next()?;
                    if scope
                        .insert(name.into_owned(), value.into_owned())
                        .is_some()
                    {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        filters.rule = history_rule(rule).ok()?;
        filters.repository = repository.map(|identity| identity.to_string());
        history_scope(scope, &mut filters).ok()?;
        Some(Self {
            limit,
            before,
            filters,
        })
    }
}

/// The organization, `mine` and period filters of the history read, with the formats and bounds
/// of the report selection and period: all three organization parameters or none, `mine` only as
/// `true`, and `from` and `to` together.
fn history_scope(
    mut parameters: std::collections::BTreeMap<String, String>,
    filters: &mut database::HistoryFilters,
) -> Result<(), StatusCode> {
    filters.organization = match (
        parameters.remove("platform"),
        parameters.remove("host"),
        parameters.remove("owner"),
    ) {
        (None, None, None) => None,
        (Some(platform), Some(host), Some(owner)) => {
            let organization = report_organization(platform, &host, &owner)?;
            Some((organization.platform, organization.host, organization.owner))
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    filters.mine = requested(parameters.remove("mine").as_deref())?;
    filters.period = match (parameters.remove("from"), parameters.remove("to")) {
        (None, None) => None,
        (Some(from), Some(to)) => {
            let period = report_period(&from, &to, true)?;
            Some((period.first, period.last))
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    Ok(())
}

/// The rule filter of the history read from its parameters, or none without them: a rule identity
/// with the bounds of the rule effectiveness report, optionally a version of it and the status of
/// its result. `400` for an incomplete or invalid rule, or a status without a rule.
fn history_rule(
    mut parameters: std::collections::BTreeMap<String, String>,
) -> Result<Option<database::RuleResultFilter>, StatusCode> {
    if parameters.is_empty() {
        return Ok(None);
    }
    let mut required = |name| parameters.remove(name).ok_or(StatusCode::BAD_REQUEST);
    let (source, path, id) = (
        required("rule_source")?,
        required("rule_path")?,
        required("rule_id")?,
    );
    let version = parameters.remove("rule_version");
    let status = parameters.remove("rule_status");
    let known_status = status
        .as_deref()
        .is_none_or(|status| matches!(status, "PASS" | "FAIL" | "ERROR" | "NOT_RUN" | "WARN"));
    if valid_rule_key(&source, &path, &id, version.as_deref(), None) && known_status {
        Ok(Some(database::RuleResultFilter {
            source,
            path,
            id,
            version,
            status,
        }))
    } else {
        Err(StatusCode::BAD_REQUEST)
    }
}

/// Whether an optional parameter that takes no value but `true` is given.
fn requested(flag: Option<&str>) -> Result<bool, StatusCode> {
    match flag {
        None => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(StatusCode::BAD_REQUEST),
    }
}

fn filter_value(pair: &str, occurrences: usize) -> Option<String> {
    let (_, value) = form_urlencoded::parse(pair.as_bytes()).next()?;
    valid_filter_value(&value, occurrences).then(|| value.into_owned())
}

fn valid_filter_value(value: &str, occurrences: usize) -> bool {
    const MAX_OCCURRENCES: usize = 10;
    const MAX_VALUE_LENGTH: usize = 256;

    occurrences < MAX_OCCURRENCES
        && !value.is_empty()
        && !value.contains('\0')
        && value.chars().nth(MAX_VALUE_LENGTH).is_none()
}

fn search_terms(value: &str) -> Option<Vec<String>> {
    let terms: Vec<_> = value.split_whitespace().map(str::to_owned).collect();
    (!terms.is_empty()).then_some(terms)
}

async fn history(
    State(pool): State<PgPool>,
    visible: Visible,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<database::Summary>>, StatusCode> {
    let page = HistoryPage::parse(query.as_deref()).ok_or(StatusCode::BAD_REQUEST)?;
    let limit = page_limit(page.limit)?;
    if let Some((_, last)) = page.filters.period {
        not_after_today(&pool, last).await?;
    }
    database::attestation_history(&pool, page.before, limit, &page.filters, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

/// The number of attestations that all pages of the history read return for the same filters.
/// The period is required, and paging parameters are not taken.
async fn history_count(
    State(pool): State<PgPool>,
    visible: Visible,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, StatusCode> {
    let page = HistoryPage::parse(query.as_deref()).ok_or(StatusCode::BAD_REQUEST)?;
    let (None, None, Some((_, last))) = (page.limit, page.before, page.filters.period) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    not_after_today(&pool, last).await?;
    database::attestation_count(&pool, &page.filters, visible.0)
        .await
        .map(|total| Json(json!({ "total": total })))
        .map_err(|error| read_failure(&error))
}

async fn read(
    State(pool): State<PgPool>,
    visible: Visible,
    Path(id): Path<String>,
) -> Result<Json<database::StoredAttestation>, StatusCode> {
    let id: Uuid = id.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    match database::attestation(&pool, id, visible.0).await {
        Ok(Some(attestation)) => Ok(Json(attestation)),
        Ok(None) => Err(StatusCode::NOT_FOUND),
        Err(error) => Err(read_failure(&error)),
    }
}

#[derive(Deserialize)]
struct OverviewQuery {
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    include_deleted: bool,
    policy_source: Option<String>,
    policy_path: Option<String>,
    policy_ref: Option<String>,
    assignment: Option<i32>,
    outcome: Option<String>,
    class_source: Option<String>,
    class_path: Option<String>,
    class_ref: Option<String>,
    class_id: Option<String>,
    property: Option<String>,
    value: Option<String>,
    verdict: Option<String>,
    policy_changes: Option<String>,
}

impl OverviewQuery {
    /// The assignment filter: all of the policy repository, directory, branch and assignment
    /// position or none of them, and an outcome only with an assignment.
    fn filter(self) -> Result<Option<AssignmentFilter>, StatusCode> {
        const OUTCOMES: [&str; 6] = [
            "no_evidence",
            "missing",
            "outdated",
            "failing",
            "waived",
            "met",
        ];
        let text = |value: &str| !value.is_empty() && !value.contains('\0');
        match (
            self.policy_source,
            self.policy_path,
            self.policy_ref,
            self.assignment,
        ) {
            (None, None, None, None) if self.outcome.is_none() => Ok(None),
            (Some(source), Some(path), Some(reference), Some(position))
                if [&source, &path, &reference]
                    .into_iter()
                    .all(|value| text(value))
                    && position >= 0
                    && self
                        .outcome
                        .as_deref()
                        .is_none_or(|outcome| OUTCOMES.contains(&outcome)) =>
            {
                Ok(Some(AssignmentFilter {
                    source,
                    path,
                    reference,
                    position,
                    outcome: self.outcome,
                }))
            }
            _ => Err(StatusCode::BAD_REQUEST),
        }
    }
}

async fn repository_overview(
    State(pool): State<PgPool>,
    Extension(config): Extension<OverviewConfig>,
    visible: Visible,
    Query(mut query): Query<OverviewQuery>,
) -> Result<Json<RepositoryOverview>, StatusCode> {
    let included = Included {
        archived: query.include_archived,
        deleted: query.include_deleted,
    };
    let additions = Additions {
        verdict: requested(query.verdict.as_deref())?,
        policy_changes: requested(query.policy_changes.as_deref())?,
    };
    let selection = selection_filters(
        (
            query.class_source.take(),
            query.class_path.take(),
            query.class_ref.take(),
            query.class_id.take(),
        ),
        (query.property.take(), query.value.take()),
    )?;
    let filter = query.filter()?;
    repository_overview::read(
        &pool,
        &config,
        included,
        visible.0,
        filter.as_ref(),
        &selection,
        additions,
    )
    .await
    .map(Json)
    .map_err(|error| read_failure(&error))
}

async fn viewer_access(
    State(pool): State<PgPool>,
    Extension(config): Extension<ViewerConfig>,
    Extension(Viewer(viewer)): Extension<Viewer>,
) -> Result<Json<viewer_access::Access>, StatusCode> {
    viewer_access::access(&pool, viewer, config.access_max_age)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitQuery {
    repository: RepositoryIdentity,
    commit: String,
}

impl CommitQuery {
    /// Whether the viewer may read the commit, after the parameters are checked.
    async fn readable(&self, pool: &PgPool, visible: &Visible) -> Result<bool, StatusCode> {
        if self.repository.is_empty()
            || self.repository.contains('\0')
            || !valid_commit(&self.commit)
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        visible
            .0
            .includes(pool, &self.repository)
            .await
            .map_err(|error| read_failure(&error))
    }
}

async fn commit_detail(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<CommitQuery>,
) -> Result<Json<Vec<database::CommitAttestation>>, StatusCode> {
    if !query.readable(&pool, &visible).await? {
        return Ok(Json(Vec::new()));
    }
    database::commit_attestations(&pool, &query.repository, &query.commit)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn commit_pushes(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<CommitQuery>,
) -> Result<Json<Value>, StatusCode> {
    if !query.readable(&pool, &visible).await? {
        return Ok(Json(json!([])));
    }
    database::commit_pushes(&pool, &query.repository, &query.commit)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn commit_evidence(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<CommitQuery>,
) -> Result<Json<Value>, StatusCode> {
    if query.repository.contains('\0') || !valid_commit(&query.commit) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let evidence = if visible
        .0
        .includes(&pool, &query.repository)
        .await
        .map_err(|error| read_failure(&error))?
    {
        database::commit_evidence(&pool, &query.repository, &query.commit)
            .await
            .map_err(|error| read_failure(&error))?
    } else {
        None
    };
    Ok(Json(json!({ "evidence": evidence })))
}

async fn commit_verdict(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<CommitQuery>,
) -> Result<Json<Value>, StatusCode> {
    if query.repository.contains('\0') || !valid_commit(&query.commit) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let seen = visible
        .0
        .includes(&pool, &query.repository)
        .await
        .map_err(|error| read_failure(&error))?;
    let repository: Option<&str> = seen.then_some(&query.repository);
    let today = database::today(&pool)
        .await
        .map_err(|error| read_failure(&error))?;
    database::commit_verdict(&pool, repository, &query.commit, today)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryQuery {
    repository: RepositoryIdentity,
}

async fn repository_policy(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<RepositoryQuery>,
) -> Result<Json<Value>, StatusCode> {
    if query.repository.is_empty() || query.repository.contains('\0') {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (sets, latest_check) = policy_evaluation::read(&pool, &query.repository, visible.0)
        .await
        .map_err(|error| read_failure(&error))?
        .unwrap_or_else(|| (json!([]), Value::Null));
    Ok(Json(json!({ "sets": sets, "latest_check": latest_check })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseKey {
    repository: RepositoryIdentity,
    version: String,
}

impl ReleaseKey {
    fn parts(&self) -> Result<(&str, &str), StatusCode> {
        if !valid_release_key_part(&self.repository) || !valid_release_key_part(&self.version) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok((&self.repository, &self.version))
    }
}

struct ReleasePage {
    limit: i64,
    before: Option<String>,
    filters: database::ReleaseFilters,
    verdict: bool,
}

impl ReleasePage {
    fn parse(query: Option<&str>, list: database::ReleaseList) -> Option<Self> {
        let (mut limit, mut before, mut verdict) = (None, None, None);
        let mut filters = database::ReleaseFilters::default();
        for (name, value) in form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
            match name.as_ref() {
                "limit" if limit.is_none() => limit = Some(value.parse::<i64>().ok()?),
                "before" if before.is_none() => before = Some(value.into_owned()),
                "verdict" if verdict.is_none() && value == "true" => verdict = Some(true),
                "repository"
                    if valid_filter_value(&value, filters.repositories.len())
                        && (list == database::ReleaseList::Latest
                            || filters.repositories.is_empty()) =>
                {
                    filters.repositories.push(RepositoryIdentity::new(&value));
                }
                "sender" if valid_filter_value(&value, filters.senders.len()) => {
                    filters.senders.push(value.into_owned());
                }
                "evidence"
                    if valid_filter_value(&value, filters.evidence.len())
                        && matches!(value.as_ref(), "PASS" | "FAIL" | "ERROR" | "none") =>
                {
                    filters.evidence.push(value.into_owned());
                }
                "q" if valid_filter_value(&value, filters.search_terms.len()) => {
                    filters.search_terms.push(search_terms(&value)?);
                }
                _ => return None,
            }
        }
        if list == database::ReleaseList::History && filters.repositories.is_empty() {
            return None;
        }
        Some(Self {
            limit: page_limit(limit).ok()?,
            before,
            filters,
            verdict: verdict.is_some(),
        })
    }
}

async fn release_history(
    State(pool): State<PgPool>,
    visible: Visible,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<database::ReleaseSummary>>, StatusCode> {
    release_list(
        &pool,
        query.as_deref(),
        database::ReleaseList::History,
        &visible,
    )
    .await
}

async fn latest_releases(
    State(pool): State<PgPool>,
    visible: Visible,
    RawQuery(query): RawQuery,
) -> Result<Json<Vec<database::ReleaseSummary>>, StatusCode> {
    release_list(
        &pool,
        query.as_deref(),
        database::ReleaseList::Latest,
        &visible,
    )
    .await
}

async fn release_list(
    pool: &PgPool,
    query: Option<&str>,
    list: database::ReleaseList,
    visible: &Visible,
) -> Result<Json<Vec<database::ReleaseSummary>>, StatusCode> {
    let page = ReleasePage::parse(query, list).ok_or(StatusCode::BAD_REQUEST)?;
    let cursor = page
        .before
        .as_deref()
        .map(serde_json::from_str::<JsonObject<ReleaseKey>>)
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .map(|JsonObject(key)| key);
    let before = cursor.as_ref().map(ReleaseKey::parts).transpose()?;
    if let Some((cursor_repository, _)) = before
        && !page.filters.repositories.is_empty()
        && !page
            .filters
            .repositories
            .iter()
            .any(|r| r.as_str() == cursor_repository)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut result =
        database::release_page(pool, list, before, page.limit, &page.filters, visible.0).await;
    if page.verdict
        && let Ok(Some(summaries)) = &mut result
        && let Err(error) = database::add_summary_verdicts(pool, summaries).await
    {
        return Err(read_failure(&error));
    }
    if let Err(sqlx::Error::Database(error)) = &result
        && !page.filters.evidence.is_empty()
        && error.code().as_deref() == Some("57014")
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    paged_response(result)
}

async fn release_detail(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(key): Query<ReleaseKey>,
) -> Result<Json<database::ReleaseDetail>, StatusCode> {
    let (repository, version) = key.parts()?;
    database::release_detail(&pool, repository, version, visible.0)
        .await
        .map_err(|error| read_failure(&error))?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeploymentPage {
    repository: Option<RepositoryIdentity>,
    limit: Option<i64>,
    before: Option<i64>,
    verdict: Option<String>,
}

async fn deployments(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(page): Query<DeploymentPage>,
) -> Result<Json<Vec<database::DeploymentSummary>>, StatusCode> {
    let repository = page.repository.as_deref();
    if repository.is_some_and(|value| !valid_release_key_part(value))
        || page.before.is_some_and(|id| id <= 0)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let limit = page_limit(page.limit)?;
    let verdict = requested(page.verdict.as_deref())?;
    let mut result =
        database::deployment_page(&pool, repository, page.before, limit, visible.0).await;
    if verdict
        && let Ok(Some(summaries)) = &mut result
        && let Err(error) = database::add_deployment_verdicts(
            &pool,
            summaries.iter_mut().map(|summary| &mut summary.deployment),
        )
        .await
    {
        return Err(read_failure(&error));
    }
    paged_response(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MonitoringHistoryPage {
    repository: RepositoryIdentity,
    limit: Option<i64>,
    before: Option<i64>,
}

async fn monitoring_history(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(page): Query<MonitoringHistoryPage>,
) -> Result<Json<Vec<MonitoringEvent>>, StatusCode> {
    if page.repository.is_empty()
        || page.repository.contains('\0')
        || page.before.is_some_and(|id| id <= 0)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let limit = page_limit(page.limit)?;
    paged_response(
        repository_monitoring::history_page(&pool, &page.repository, page.before, limit, visible.0)
            .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportQuery {
    all: Option<String>,
    mine: Option<String>,
    platform: Option<String>,
    host: Option<String>,
    owner: Option<String>,
    repository: Option<String>,
    policy_source: Option<String>,
    policy_path: Option<String>,
    policy_ref: Option<String>,
    rule_set_source: Option<String>,
    rule_set_path: Option<String>,
    rule_set_id: Option<String>,
    class_source: Option<String>,
    class_path: Option<String>,
    class_ref: Option<String>,
    class_id: Option<String>,
    property: Option<String>,
    value: Option<String>,
    from: String,
    to: String,
    rule_source: Option<String>,
    rule_path: Option<String>,
    rule_id: Option<String>,
    rule_version: Option<String>,
    execution_point: Option<String>,
    rank: Option<String>,
    outcomes: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

impl ReportQuery {
    /// The scope and period of a report that selects no rule.
    async fn parse(mut self, pool: &PgPool) -> Result<(Scope, Period), StatusCode> {
        match self.take_rule()? {
            Some(_) => Err(StatusCode::BAD_REQUEST),
            None => self.parse_scope(pool).await,
        }
    }

    /// The scope and period of a report whose scope must be a set of repositories.
    async fn parse_repositories(self, pool: &PgPool) -> Result<(Scope, Period), StatusCode> {
        let (scope, period) = self.parse(pool).await?;
        if scope.names_repositories() {
            Ok((scope, period))
        } else {
            Err(StatusCode::BAD_REQUEST)
        }
    }

    /// The rule version and execution point that all five rule parameters name, or none when
    /// none is given. A rule without metadata has an empty source, path and version.
    fn take_rule(&mut self) -> Result<Option<RuleKey>, StatusCode> {
        match (
            self.rule_source.take(),
            self.rule_path.take(),
            self.rule_id.take(),
            self.rule_version.take(),
            self.execution_point.take(),
        ) {
            (None, None, None, None, None) => Ok(None),
            (Some(source), Some(path), Some(id), Some(version), Some(execution_point)) => {
                if valid_rule_key(&source, &path, &id, Some(&version), Some(&execution_point)) {
                    Ok(Some(RuleKey {
                        source,
                        path,
                        id,
                        version,
                        execution_point,
                    }))
                } else {
                    Err(StatusCode::BAD_REQUEST)
                }
            }
            _ => Err(StatusCode::BAD_REQUEST),
        }
    }

    /// The scope that one single-object group of parameters or an attribute selection names, and
    /// a period of at most 400 days that ends no later than today. A handler takes the parameters
    /// `rank` and `outcomes` that it supports first; any left is not valid for the report.
    async fn parse_scope(self, pool: &PgPool) -> Result<(Scope, Period), StatusCode> {
        if self.rank.is_some() || self.outcomes.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        let period = report_period(&self.from, &self.to, self.include_archived)?;
        let all = requested(self.all.as_deref())?;
        let mine = requested(self.mine.as_deref())?;
        let filters = selection_filters(
            (
                self.class_source,
                self.class_path,
                self.class_ref,
                self.class_id,
            ),
            (self.property, self.value),
        )?;
        let selecting = mine || !filters.is_empty();
        let scope = match (
            (self.platform, self.host, self.owner),
            self.repository,
            (self.policy_source, self.policy_path, self.policy_ref),
            (self.rule_set_source, self.rule_set_path, self.rule_set_id),
        ) {
            ((None, None, None), None, (None, None, None), (None, None, None))
                if all != selecting =>
            {
                Scope::Selection {
                    organization: None,
                    mine,
                    filters,
                }
            }
            (
                (Some(platform), Some(host), Some(owner)),
                None,
                (None, None, None),
                (None, None, None),
            ) if !all => Scope::Selection {
                organization: Some(report_organization(platform, &host, &owner)?),
                mine,
                filters,
            },
            _ if all || selecting => return Err(StatusCode::BAD_REQUEST),
            ((None, None, None), Some(repository), (None, None, None), (None, None, None)) => {
                Scope::Repository(report_repository(&repository)?.to_string())
            }
            (
                (None, None, None),
                None,
                (Some(source), Some(path), Some(branch_ref)),
                (None, None, None),
            ) => {
                let policy = report_policy(source, path, branch_ref)?;
                Scope::Policy {
                    source: policy.source,
                    path: policy.path,
                    reference: policy.branch_ref,
                }
            }
            (
                (None, None, None),
                None,
                (None, None, None),
                (Some(source), Some(path), Some(id)),
            ) if valid_rule_identity(&source, &path, &id) => Scope::RuleSet { source, path, id },
            _ => return Err(StatusCode::BAD_REQUEST),
        };
        not_after_today(pool, period.last).await?;
        Ok((scope, period))
    }
}

/// The rule that a rule source, path, ID and, when given, version and execution point name, with
/// the bounds of the rule effectiveness report. A rule without metadata has an empty source, path
/// and version.
fn valid_rule_key(
    source: &str,
    path: &str,
    id: &str,
    version: Option<&str>,
    execution_point: Option<&str>,
) -> bool {
    let version = version.unwrap_or_default();
    let without_metadata = source.is_empty() && path.is_empty() && version.is_empty();
    let with_metadata =
        valid_rule_identity(source, path, id) && (version.is_empty() || valid_version(version));
    let named = |value: &str| !value.is_empty() && !value.contains('\0');
    (without_metadata || with_metadata) && named(id) && execution_point.is_none_or(named)
}

/// A period of at most 400 days from `from` to `to`, whose end the caller checks with
/// `not_after_today`.
fn report_period(from: &str, to: &str, include_archived: bool) -> Result<Period, StatusCode> {
    let first = report_date(from)?;
    let last = report_date(to)?;
    let days = (last - first).num_days();
    if (0..reports::MAX_PERIOD_DAYS).contains(&days) {
        Ok(Period {
            first,
            last,
            include_archived,
        })
    } else {
        Err(StatusCode::BAD_REQUEST)
    }
}

/// A calendar date `YYYY-MM-DD`.
fn report_date(value: &str) -> Result<chrono::NaiveDate, StatusCode> {
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .filter(|_| value.len() == 10)
        .ok_or(StatusCode::BAD_REQUEST)
}

/// Rejects a day that has not begun yet.
async fn not_after_today(pool: &PgPool, day: chrono::NaiveDate) -> Result<(), StatusCode> {
    let today = database::today(pool)
        .await
        .map_err(|error| read_failure(&error))?;
    if day <= today {
        Ok(())
    } else {
        Err(StatusCode::BAD_REQUEST)
    }
}

/// A policy that a report or filter names, valid as on policy registrations.
fn report_policy(
    source: String,
    path: String,
    branch_ref: String,
) -> Result<PolicySource, StatusCode> {
    let policy = PolicySource {
        source,
        path,
        branch_ref,
    };
    if policy.is_valid().map_err(|error| {
        tracing::error!(%error, "cannot validate the report policy");
        StatusCode::INTERNAL_SERVER_ERROR
    })? {
        Ok(policy)
    } else {
        Err(StatusCode::BAD_REQUEST)
    }
}

/// The class filter, all of the policy source, path, ref and class ID or none of them, and the
/// custom property filter, a property name and value or neither, of a selection of repositories.
fn selection_filters(
    class: (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ),
    property: (Option<String>, Option<String>),
) -> Result<SelectionFilters, StatusCode> {
    let class = match class {
        (None, None, None, None) => None,
        (Some(source), Some(path), Some(branch_ref), Some(id)) if valid_class_id(&id) => {
            let policy = report_policy(source, path, branch_ref)?;
            Some(ClassFilter {
                source: policy.source,
                path: policy.path,
                reference: policy.branch_ref,
                id,
            })
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let text = |value: &str| (1..=75).contains(&value.chars().count()) && !value.contains('\0');
    let property = match property {
        (None, None) => None,
        (Some(name), Some(value)) if text(&name) && text(&value) => {
            Some(PropertyFilter { name, value })
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    Ok(SelectionFilters { class, property })
}

/// A class ID of a policy document: 1 to 128 ASCII letters, digits, underscores and hyphens.
fn valid_class_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The owner of an organization filter, valid as on binding writes.
fn report_organization(
    platform: String,
    host: &str,
    owner: &str,
) -> Result<reports::Organization, StatusCode> {
    let owner = policy_bindings::Owner {
        platform,
        host: RepositoryIdentity::new(host),
        name: RepositoryIdentity::new(owner),
    };
    if !owner.is_valid().map_err(|error| {
        tracing::error!(%error, "cannot validate the report owner");
        StatusCode::INTERNAL_SERVER_ERROR
    })? {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(reports::Organization {
        platform: owner.platform,
        host: owner.host.to_string(),
        owner: owner.name.to_string(),
    })
}

fn report_repository(repository: &str) -> Result<RepositoryIdentity, StatusCode> {
    (!repository.is_empty() && !repository.contains('\0'))
        .then(|| RepositoryIdentity::new(repository))
        .ok_or(StatusCode::BAD_REQUEST)
}

async fn compliance_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<reports::Compliance>, StatusCode> {
    let (scope, period) = query.parse(&pool).await?;
    reports::compliance(&pool, &scope, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn state_changes_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (scope, period) = query.parse_repositories(&pool).await?;
    reports::state_changes(&pool, &scope, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn releases_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (scope, period) = query.parse_repositories(&pool).await?;
    reports::releases(&pool, &scope, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn deployments_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (scope, period) = query.parse_repositories(&pool).await?;
    reports::deployments(&pool, &scope, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn violations_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(mut query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let outcomes = match query.outcomes.take().as_deref() {
        None | Some("failing") => reports::ViolationOutcomes::Failing,
        Some("unmet") => reports::ViolationOutcomes::Unmet,
        Some("all") => reports::ViolationOutcomes::All,
        Some(_) => return Err(StatusCode::BAD_REQUEST),
    };
    let (scope, period) = query.parse(&pool).await?;
    let within_one_organization = matches!(
        scope,
        reports::Scope::Repository(_)
            | reports::Scope::Selection {
                organization: Some(_),
                ..
            }
    );
    let allowed = match outcomes {
        reports::ViolationOutcomes::Failing => true,
        reports::ViolationOutcomes::Unmet => within_one_organization,
        reports::ViolationOutcomes::All => matches!(scope, reports::Scope::Repository(_)),
    };
    if !allowed {
        return Err(StatusCode::BAD_REQUEST);
    }
    reports::violations(&pool, &scope, &period, outcomes, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn rule_set_versions_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (scope, period) = query.parse(&pool).await?;
    let reports::Scope::RuleSet { source, path, id } = &scope else {
        return Err(StatusCode::BAD_REQUEST);
    };
    reports::rule_set_versions(&pool, (source, path, id), &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn exemptions_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (scope, period) = query.parse(&pool).await?;
    reports::exemptions(&pool, &scope, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn rule_effectiveness_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(mut query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let rule = query.take_rule()?;
    let by_errors = match query.rank.take().as_deref() {
        None | Some("failures") => false,
        Some("errors") => true,
        Some(_) => return Err(StatusCode::BAD_REQUEST),
    };
    let (scope, period) = query.parse_scope(&pool).await?;
    reports::rule_effectiveness(&pool, &scope, &period, rule.as_ref(), by_errors, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFailuresQuery {
    rule_source: String,
    rule_path: String,
    rule_id: String,
    rule_version: Option<String>,
    execution_point: Option<String>,
    from: String,
    to: String,
}

async fn rule_failures(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<RuleFailuresQuery>,
) -> Result<Json<Value>, StatusCode> {
    if !valid_rule_key(
        &query.rule_source,
        &query.rule_path,
        &query.rule_id,
        query.rule_version.as_deref(),
        query.execution_point.as_deref(),
    ) {
        return Err(StatusCode::BAD_REQUEST);
    }
    // The read of where a rule failed is not a report over a scope and keeps counting archived
    // repositories.
    let period = report_period(&query.from, &query.to, true)?;
    not_after_today(&pool, period.last).await?;
    let rule = reports::RuleFilter {
        source: query.rule_source,
        path: query.rule_path,
        id: query.rule_id,
        version: query.rule_version,
        execution_point: query.execution_point,
    };
    reports::rule_failures(&pool, &rule, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleUsageQuery {
    #[serde(rename = "rule_source")]
    source: String,
    #[serde(rename = "rule_path")]
    path: String,
    #[serde(rename = "rule_id")]
    id: String,
    #[serde(rename = "rule_version")]
    version: Option<String>,
}

async fn rule_usage(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<RuleUsageQuery>,
) -> Result<Json<Value>, StatusCode> {
    if !valid_rule_key(
        &query.source,
        &query.path,
        &query.id,
        query.version.as_deref(),
        None,
    ) {
        return Err(StatusCode::BAD_REQUEST);
    }
    database::rule_usage(
        &pool,
        &query.source,
        &query.path,
        &query.id,
        query.version.as_deref(),
        visible.0,
    )
    .await
    .map(Json)
    .map_err(|error| read_failure(&error))
}

async fn hook_friction_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (scope, period) = query.parse(&pool).await?;
    reports::hook_friction(&pool, &scope, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

async fn hook_coverage_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, StatusCode> {
    let (scope, period) = query.parse(&pool).await?;
    reports::hook_coverage(&pool, &scope, &period, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PointInTimeQuery {
    repository: String,
    date: String,
}

async fn point_in_time_report(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(query): Query<PointInTimeQuery>,
) -> Result<Json<Value>, StatusCode> {
    let repository = report_repository(&query.repository)?;
    let date = report_date(&query.date)?;
    not_after_today(&pool, date).await?;
    reports::point_in_time(&pool, &repository, date, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

fn read_failure(error: &sqlx::Error) -> StatusCode {
    tracing::error!(%error, "cannot read from the ledger");
    StatusCode::INTERNAL_SERVER_ERROR
}

fn page_limit(limit: Option<i64>) -> Result<i64, StatusCode> {
    let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE);
    (1..=MAX_PAGE_SIZE)
        .contains(&limit)
        .then_some(limit)
        .ok_or(StatusCode::BAD_REQUEST)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryPage {
    limit: Option<i64>,
    before: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RulePage {
    limit: Option<i64>,
    before: Option<String>,
    #[serde(default)]
    include_archived: bool,
    q: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryIdentity {
    source: String,
    path: String,
    id: String,
    version: Option<String>,
}

impl RegistryIdentity {
    fn parts(&self) -> Result<(&str, &str, &str), StatusCode> {
        (valid_rule_identity(&self.source, &self.path, &self.id)
            && self.version.as_deref().is_none_or(valid_version))
        .then_some((self.source.as_str(), self.path.as_str(), self.id.as_str()))
        .ok_or(StatusCode::BAD_REQUEST)
    }
}

impl RegistryPage {
    fn parameters(self) -> Result<database::RegistryRead, StatusCode> {
        let limit = page_limit(self.limit)?;
        let before = self
            .before
            .as_deref()
            .map(serde_json::from_str::<JsonObject<database::RegistryCursor>>)
            .transpose()
            .map_err(|_| StatusCode::BAD_REQUEST)?
            .map(|JsonObject(cursor)| cursor);
        if before.as_ref().is_some_and(|cursor| {
            !valid_rule_identity(&cursor.source, &cursor.path, &cursor.id)
                || !valid_version(&cursor.version)
                || cursor.scan.registrations < 1
        }) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(database::RegistryRead {
            before,
            limit,
            include_archived: self.include_archived,
        })
    }
}

async fn rules(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(page): Query<RulePage>,
) -> Result<Json<Vec<database::RegistryEntry<database::RegisteredRule>>>, StatusCode> {
    if page
        .q
        .as_deref()
        .is_some_and(|search| !valid_filter_value(search, 0))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let read = RegistryPage {
        limit: page.limit,
        before: page.before,
        include_archived: page.include_archived,
    }
    .parameters()?;
    paged_response(database::registered_rules(&pool, &read, page.q.as_deref(), visible.0).await)
}

async fn rule_sets(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(page): Query<RegistryPage>,
) -> Result<Json<Vec<database::RegistryEntry<database::RuleSetSummary>>>, StatusCode> {
    paged_response(database::registered_sets(&pool, &page.parameters()?, visible.0).await)
}

fn paged_response<T>(
    page: Result<Option<Vec<T>>, sqlx::Error>,
) -> Result<Json<Vec<T>>, StatusCode> {
    page.map_err(|error| read_failure(&error))?
        .map(Json)
        .ok_or(StatusCode::BAD_REQUEST)
}

async fn rule_detail(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(identity): Query<RegistryIdentity>,
) -> Result<Json<Vec<database::RuleVersion>>, StatusCode> {
    let (source, path, id) = identity.parts()?;
    version_history(
        database::registered_rule_versions(
            &pool,
            source,
            path,
            id,
            identity.version.as_deref(),
            visible.0,
        )
        .await,
    )
}

async fn rule_set_detail(
    State(pool): State<PgPool>,
    Query(identity): Query<RegistryIdentity>,
) -> Result<Json<Vec<database::RuleSetVersion>>, StatusCode> {
    let (source, path, id) = identity.parts()?;
    version_history(
        database::registered_set_versions(&pool, source, path, id, identity.version.as_deref())
            .await,
    )
}

async fn rule_set_compliance(
    State(pool): State<PgPool>,
    visible: Visible,
    Query(identity): Query<RegistryIdentity>,
) -> Result<Json<Vec<database::RuleSetCompliance>>, StatusCode> {
    let (source, path, id) = identity.parts()?;
    database::rule_set_compliance(
        &pool,
        source,
        path,
        id,
        identity.version.as_deref(),
        visible.0,
    )
    .await
    .map(Json)
    .map_err(|error| read_failure(&error))
}

async fn completed_rule_sets(
    State(pool): State<PgPool>,
    visible: Visible,
) -> Result<Json<Vec<database::CompletedRuleSets>>, StatusCode> {
    database::completed_rule_sets(&pool, visible.0)
        .await
        .map(Json)
        .map_err(|error| read_failure(&error))
}

fn version_history<T>(versions: Result<Vec<T>, sqlx::Error>) -> Result<Json<Vec<T>>, StatusCode> {
    let versions = versions.map_err(|error| read_failure(&error))?;
    if versions.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(versions))
}

fn storage_failure(error: &sqlx::Error) -> StatusCode {
    if let Some(database_error) = error.as_database_error()
        && database_error
            .code()
            .is_some_and(|code| code.starts_with("23"))
    {
        tracing::debug!(
            constraint = database_error.constraint(),
            "attestation violates a storage constraint"
        );
        StatusCode::BAD_REQUEST
    } else {
        tracing::error!(%error, "cannot store the attestation");
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

async fn shutdown_signal() {
    let interrupt = async {
        let _ = signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut stream) = signal::unix::signal(signal::unix::SignalKind::terminate()) {
            stream.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {},
        () = terminate => {},
    }
}
