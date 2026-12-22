mod support {
    pub mod bare_envelope;
    pub mod envelope;
    pub mod migrated;
    pub mod postgres;
}

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use ledger::{database, http};
use serde_json::Value;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use support::bare_envelope::bare_attestation_envelope;
use support::migrated::{migrated_pool, migrated_postgres};
use tower::ServiceExt;
use tracing::subscriber::DefaultGuard;
use uuid::Uuid;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const REQUEST_ID: &str = "0193b1f4-6a2e-4c8b-9d3f-1e2a3b4c5d6e";
const OTHER_REQUEST_ID: &str = "0193b1f4-6a2e-7c8b-9d3f-1e2a3b4c5d6f";
const UNREACHABLE_DATABASE: &str = "postgres://postgres:none@127.0.0.1:1/postgres";

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    fn capture() -> (Self, DefaultGuard) {
        let logs = Self::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .json()
            .flatten_event(true)
            .with_current_span(true)
            .with_span_list(false)
            .with_writer({
                let logs = logs.clone();
                move || logs.clone()
            })
            .finish();
        // The tests run on a current-thread runtime, so the scoped subscriber sees every line.
        let guard = tracing::subscriber::set_default(subscriber);
        (logs, guard)
    }

    fn lines(&self) -> Vec<(String, Value)> {
        let bytes = self.0.lock().unwrap();
        std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .map(|line| (line.to_owned(), serde_json::from_str(line).unwrap()))
            .collect()
    }

    fn take(&self) -> Vec<(String, Value)> {
        let lines = self.lines();
        self.0.lock().unwrap().clear();
        lines
    }
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Vec<u8>) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, body.to_vec())
}

fn ingest_request(request_id: &str) -> Request<Body> {
    Request::post("/v1/attestations")
        .header("x-request-id", request_id)
        .body(Body::from(
            bare_attestation_envelope("github.com/example/logged", &["ci"], COMMIT, &["PASS"])
                .to_string(),
        ))
        .unwrap()
}

fn request_line<'a>(lines: &'a [(String, Value)], message: &str) -> &'a Value {
    let matching: Vec<_> = lines
        .iter()
        .filter(|(_, entry)| entry["message"] == message)
        .collect();
    assert_eq!(matching.len(), 1, "{lines:?}");
    &matching[0].1
}

// @verifies REQ-0082: a valid request ID covers every line written while the request is handled.
// @verifies REQ-0083: each completed write logs one line with its outcome and timing.
// @verifies REQ-0084: request lines are info below status 500 and error from 500 up.
#[tokio::test]
async fn a_supplied_request_id_covers_reads_writes_and_failures() {
    let (logs, _guard) = LogBuffer::capture();
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    let app = http::router(pool.clone());

    let (status, body) = send(&app, ingest_request(REQUEST_ID)).await;
    assert_eq!(status, StatusCode::CREATED);
    let write = request_line(&logs.take(), "write request").clone();
    assert_eq!(write["level"], "INFO");
    assert_eq!(write["route"], "/v1/attestations");
    assert_eq!(write["status"], 201);
    assert_eq!(write["span"]["request_id"], REQUEST_ID);

    let receipt: Value = serde_json::from_slice(&body).unwrap();
    let id = receipt["id"].as_str().unwrap();
    let (status, _) = send(
        &app,
        Request::get(format!("/v1/attestations/{id}"))
            .header("x-viewer-id", "1")
            .header("x-request-id", OTHER_REQUEST_ID)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let read = request_line(&logs.take(), "read request").clone();
    assert_eq!(read["level"], "INFO");
    assert_eq!(read["span"]["request_id"], OTHER_REQUEST_ID);

    pool.close().await;
    let (status, _) = send(&app, ingest_request(REQUEST_ID)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let lines = logs.take();
    let failure = request_line(&lines, "cannot store the attestation");
    assert_eq!(failure["level"], "ERROR");
    assert_eq!(failure["span"]["request_id"], REQUEST_ID);
    let write = request_line(&lines, "write request");
    assert_eq!(write["level"], "ERROR");
    assert_eq!(write["status"], 500);
    assert_eq!(write["span"]["request_id"], REQUEST_ID);
}

// @verifies REQ-0011: a storage constraint that rejects an attestation is logged by name at debug level.
#[tokio::test]
async fn an_ingest_constraint_failure_logs_the_constraint_name() {
    let postgres = migrated_postgres().await;
    let pool = migrated_pool(&postgres).await;
    sqlx::query("alter table attestations add constraint reject_test_ingest check (false)")
        .execute(&pool)
        .await
        .unwrap();
    let (logs, _guard) = LogBuffer::capture();
    let app = http::router(pool);

    let (status, body) = send(&app, ingest_request(REQUEST_ID)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, Vec::<u8>::new());

    let lines = logs.take();
    let failure = request_line(&lines, "attestation violates a storage constraint");
    assert_eq!(failure["level"], "DEBUG");
    assert_eq!(failure["constraint"], "reject_test_ingest");
    assert_eq!(failure["span"]["request_id"], REQUEST_ID);
    assert!(
        !lines
            .iter()
            .any(|(line, _)| line.contains("github.com/example/logged"))
    );
}

// @verifies REQ-0082: an absent, repeated or malformed request ID is replaced and changes no answer.
#[tokio::test]
async fn an_unusable_request_id_is_replaced_without_changing_the_answer() {
    let (logs, _guard) = LogBuffer::capture();
    let postgres = migrated_postgres().await;
    let app = http::router(migrated_pool(&postgres).await);
    let viewer_access = |request_ids: &[&str]| {
        let mut request = Request::get("/v1/viewer/access").header("x-viewer-id", "1");
        for request_id in request_ids {
            request = request.header("x-request-id", *request_id);
        }
        request.body(Body::empty()).unwrap()
    };
    let expected = send(&app, viewer_access(&[])).await;
    assert_eq!(expected.0, StatusCode::OK);

    for request_ids in [
        &[][..],
        &[REQUEST_ID, REQUEST_ID],
        &[REQUEST_ID, OTHER_REQUEST_ID],
        &["not-a-uuid"],
        &["0193b1f46a2e4c8b9d3f1e2a3b4c5d6e"],
        &["{0193b1f4-6a2e-4c8b-9d3f-1e2a3b4c5d6e}"],
        &["0193b1f4-6a2e-4c8b-9d3f-1e2a3b4c5d6"],
    ] {
        logs.take();
        assert_eq!(send(&app, viewer_access(request_ids)).await, expected);
        let lines = logs.take();
        let generated = request_line(&lines, "read request")["span"]["request_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let parsed = Uuid::try_parse(&generated).unwrap();
        assert_eq!(parsed.get_version_num(), 7, "{request_ids:?}");
        assert_eq!(parsed.hyphenated().to_string(), generated);
        assert!(!request_ids.contains(&generated.as_str()));
    }
}

// @verifies REQ-0083: the write line names the route pattern and omits request data.
#[tokio::test]
async fn write_requests_log_the_route_and_omit_request_data() {
    let (logs, _guard) = LogBuffer::capture();
    let pool = database::connect_lazily(UNREACHABLE_DATABASE).unwrap();
    let app = http::router(pool);

    let (status, _) = send(
        &app,
        Request::post("/v1/commit-links?private_query=private-value")
            .header("x-private-header", "private-header-value")
            .body(Body::from("private-body"))
            .unwrap(),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    let lines = logs.lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let (line, entry) = &lines[0];
    assert_eq!(entry["message"], "write request");
    assert_eq!(entry["level"], "INFO");
    assert_eq!(entry["route"], "/v1/commit-links");
    assert_eq!(entry["status"], 400);
    assert!(entry["duration_ms"].as_f64().unwrap() >= 0.0);
    for private in [
        "private_query",
        "private-value",
        "x-private-header",
        "private-header-value",
        "private-body",
    ] {
        assert!(!line.contains(private), "{line}");
    }
}

// @verifies REQ-0083: the health probes write no request line and carry no request ID.
#[tokio::test]
async fn health_probes_log_no_request() {
    let (logs, _guard) = LogBuffer::capture();
    let pool = database::connect_lazily(UNREACHABLE_DATABASE).unwrap();
    let app = http::router(pool);

    for (path, expected) in [
        ("/healthz", StatusCode::OK),
        ("/readyz", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let request = Request::get(path)
            .header("x-request-id", REQUEST_ID)
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&app, request).await.0, expected);
    }

    for (line, entry) in logs.lines() {
        assert!(entry.get("span").is_none(), "{line}");
        assert!(!line.contains("request"), "{line}");
    }
}
