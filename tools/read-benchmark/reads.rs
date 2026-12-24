use anyhow::{Context, Result, ensure};
use axum::{
    Router, body,
    http::{Request, StatusCode},
};
use form_urlencoded::Serializer;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::dataset::{Attestation, Policy, identity};

const RULES: &str = "github.com/benchmark/rules";

pub async fn cases(
    router: &Router,
    attestation: &Attestation,
    busy: Option<(String, &str)>,
    bound: &Policy,
) -> Result<Vec<String>> {
    let repository = attestation.repository_identity();
    let scope = [("repository", repository.as_str())];
    let required = required_repository(router).await?;
    let commit = [scope[0], ("commit", attestation.commit.as_str())];
    let rule = [("source", RULES), ("path", "checks"), ("id", "check-0")];
    let set = [("source", RULES), ("path", "sets"), ("id", "set-0")];
    let source = identity(&bound.owner, &bound.repository);
    let policy = [
        ("source", source.as_str()),
        ("path", "."),
        ("ref", "refs/heads/main"),
    ];
    let mut reads = vec![
        "/v1/attestations/latest".to_owned(),
        uri("/v1/attestations/newest-by-point", scope),
        format!("/v1/attestations/{}", attestation.id),
        "/v1/repositories/overview".to_owned(),
        uri(
            "/v1/repositories/policy",
            [("repository", required.as_str())],
        ),
        uri("/v1/repositories/commit-evidence", commit),
        uri("/v1/commits/detail", commit),
        uri(
            "/v1/releases/detail",
            scope
                .into_iter()
                .chain([("version", attestation.version.as_str())]),
        ),
        // A release within the policy period, whose verdict lists what was required.
        uri(
            "/v1/releases/detail",
            scope.into_iter().chain([("version", "v9.0.0")]),
        ),
        uri("/v1/rules/detail", rule),
        uri(
            "/v1/rules/usage",
            [
                ("rule_source", RULES),
                ("rule_path", "checks"),
                ("rule_id", "check-0"),
            ],
        ),
        uri("/v1/rule-sets/detail", set),
        uri("/v1/rule-sets/compliance", set),
        uri("/v1/policy-registrations", policy),
        "/v1/repositories/completed-rule-sets".to_owned(),
    ];
    reads.push(commit_verdict_read(router).await?);
    let binding_query = [
        ("platform", "github"),
        ("host", "github.com"),
        ("owner", bound.owner.as_str()),
    ];
    reads.push(uri("/v1/policy-bindings/summary", binding_query));
    // The policies of the bound owner as of today and as of a day within the policy period.
    let past = (crate::dataset::epoch().date_naive() + chrono::TimeDelta::days(34)).to_string();
    let today = chrono::Utc::now().date_naive().to_string();
    for date in [today.as_str(), past.as_str()] {
        reads.push(uri(
            "/v1/policy-bindings/as-of",
            binding_query.into_iter().chain([("date", date)]),
        ));
    }
    reads.push(policy_version_read(router, &uri("/v1/policy-registrations", policy)).await?);
    let reports = report_reads(&binding_query, &policy, &set, &required);
    reads.push(rule_series_read(router, &reports[0]).await?);
    reads.push(rule_failures_read(router).await?);
    reads.extend(rule_list_reads(router).await?);
    reads.extend(reports);
    if let Some((repository, commit)) = &busy {
        let pushed = [("repository", repository.as_str()), ("commit", *commit)];
        reads.push(uri("/v1/commits/detail", pushed));
        reads.push(uri("/v1/commits/pushes", pushed));
        // The point in time of the repository with the longest history, which names the check in
        // force then among its many Git-hook runs, today and on a past day.
        let past = (crate::dataset::epoch().date_naive() + chrono::TimeDelta::days(34)).to_string();
        let today = chrono::Utc::now().date_naive().to_string();
        for date in [today.as_str(), past.as_str()] {
            reads.push(uri(
                "/v1/reports/point-in-time",
                [("repository", repository.as_str()), ("date", date)],
            ));
        }
    }
    reads.extend(overview_reads(&source));
    let first = uri("/v1/policy-bindings", binding_query);
    let page: Value = serde_json::from_slice(&get(router, &first).await?)?;
    if let Some(before) = page["next_before"].as_str() {
        reads.push(uri(
            "/v1/policy-bindings",
            binding_query.into_iter().chain([("before", before)]),
        ));
    }
    reads.push(first);

    let verdict = [("verdict", "true")];
    let scope_verdict = [scope[0], verdict[0]];
    let (first_day, last_day) = longest_period();
    let (first_day, last_day) = (first_day.to_string(), last_day.to_string());
    let period = [("from", first_day.as_str()), ("to", last_day.as_str())];
    // The count of the attestations of every visible repository over the longest period.
    reads.push(uri("/v1/attestations/count", period));
    for (path, filter, limit, cursor) in [
        ("/v1/attestations", &[][..], 10, Cursor::Id),
        ("/v1/attestations", &[], 100, Cursor::Id),
        ("/v1/attestations", &scope, 100, Cursor::Id),
        ("/v1/attestations", &binding_query, 100, Cursor::Id),
        ("/v1/attestations", &[("mine", "true")], 100, Cursor::Id),
        ("/v1/attestations", &period, 100, Cursor::Id),
        ("/v1/releases/latest", &[], 10, Cursor::Release),
        ("/v1/releases/latest", &[], 100, Cursor::Release),
        ("/v1/releases", &scope, 100, Cursor::Release),
        ("/v1/releases/latest", &verdict, 10, Cursor::Release),
        ("/v1/releases/latest", &verdict, 100, Cursor::Release),
        ("/v1/releases", &scope_verdict, 100, Cursor::Release),
        ("/v1/deployments", &[], 10, Cursor::Id),
        ("/v1/deployments", &[], 100, Cursor::Id),
        ("/v1/deployments", &scope, 100, Cursor::Id),
        ("/v1/deployments", &verdict, 100, Cursor::Id),
        ("/v1/rules", &[], 100, Cursor::Registry),
        ("/v1/rule-sets", &[], 100, Cursor::Registry),
    ] {
        let page_size = limit.to_string();
        let query = filter
            .iter()
            .copied()
            .chain([("limit", page_size.as_str())]);
        let first = uri(path, query.clone());
        // A page that cannot be read has no cursor; the measurement reports the failure itself.
        let Ok(bytes) = get(router, &first).await else {
            reads.push(first);
            continue;
        };
        let page: Vec<Value> = serde_json::from_slice(&bytes)
            .with_context(|| format!("cannot decode the page at {first}"))?;
        if let Some(last) = page.last().filter(|_| page.len() == limit) {
            let before = cursor.encode(last)?;
            reads.push(uri(path, query.chain([("before", before.as_str())])));
        }
        reads.push(first);
    }
    Ok(reads)
}

/// The longest period of the reports, 400 days that end a month after the year of history that the
/// benchmark seeds before the fixture's epoch.
fn longest_period() -> (chrono::NaiveDate, chrono::NaiveDate) {
    let last_day = crate::dataset::epoch().date_naive() + chrono::TimeDelta::days(34);
    (last_day - chrono::TimeDelta::days(399), last_day)
}

/// The reports over the longest period, which ends a month after the year of history that the
/// benchmark seeds before the fixture's epoch, of the owner of the bound policy, of that policy and
/// of a Rule Set, the reports that read state intervals also over the last 30 days of that period,
/// every report also of all visible repositories and of the viewer's own, the compliance and rule
/// effectiveness reports of the class `class-00` of the bound policy and of the gold tier, and the
/// point in time today of a repository with required Rule Sets, the intervals of every unmet
/// outcome of the owner and of its class over the whole period, the versions of the Rule Set that
/// every check binds over the whole period, the state changes of all visible
/// repositories over the whole period and over the last 30 days of the seeded history, and the
/// releases of all visible
/// repositories over the last 90 days of the period. The violation and exemption
/// reports of all visible repositories and of the gold tier, which spans every owner, are measured
/// against the interim budget of ledger:REQ-0158.
fn report_reads<'a>(
    owner: &[(&'static str, &'a str); 3],
    policy: &[(&str, &'a str); 3],
    set: &[(&str, &'a str); 3],
    repository: &str,
) -> Vec<String> {
    let (first_day, last_day) = longest_period();
    let first = first_day.to_string();
    let recent = (last_day - chrono::TimeDelta::days(29)).to_string();
    let last = last_day.to_string();
    let scopes = [
        *owner,
        renamed(policy, ["policy_source", "policy_path", "policy_ref"]),
        renamed(set, ["rule_set_source", "rule_set_path", "rule_set_id"]),
    ];
    let mut reads = Vec::new();
    for report in [
        "rule-effectiveness",
        "compliance",
        "violations",
        "exemptions",
        "hook-friction",
        "hook-coverage",
    ] {
        for scope in &scopes {
            reads.push(uri(
                &format!("/v1/reports/{report}"),
                scope
                    .iter()
                    .copied()
                    .chain([("from", first.as_str()), ("to", last.as_str())]),
            ));
        }
    }
    for report in ["compliance", "violations", "exemptions"] {
        for scope in &scopes {
            reads.push(uri(
                &format!("/v1/reports/{report}"),
                scope
                    .iter()
                    .copied()
                    .chain([("from", recent.as_str()), ("to", last.as_str())]),
            ));
        }
    }
    for report in [
        "rule-effectiveness",
        "compliance",
        "violations",
        "exemptions",
        "hook-friction",
        "hook-coverage",
    ] {
        for selection in [("all", "true"), ("mine", "true")] {
            reads.push(uri(
                &format!("/v1/reports/{report}"),
                [selection, ("from", first.as_str()), ("to", last.as_str())],
            ));
        }
    }
    let class = class_filter(policy[0].1);
    for report in ["compliance", "rule-effectiveness"] {
        for selection in [&class[..], &TIER[..]] {
            reads.push(uri(
                &format!("/v1/reports/{report}"),
                selection
                    .iter()
                    .copied()
                    .chain([("from", first.as_str()), ("to", last.as_str())]),
            ));
        }
    }
    reads.push(uri(
        "/v1/reports/rule-effectiveness",
        owner.iter().copied().chain([
            ("from", first.as_str()),
            ("to", last.as_str()),
            ("rank", "errors"),
        ]),
    ));
    reads.push(uri(
        "/v1/reports/violations",
        [
            ("repository", repository),
            ("from", first.as_str()),
            ("to", last.as_str()),
            ("outcomes", "all"),
        ],
    ));
    // The intervals of every unmet outcome of the owner and of its class over the whole period.
    let class_of_owner: Vec<(&str, &str)> = owner.iter().chain(class.iter()).copied().collect();
    for selection in [&owner[..], &class_of_owner[..]] {
        reads.push(uri(
            "/v1/reports/violations",
            selection.iter().copied().chain([
                ("from", first.as_str()),
                ("to", last.as_str()),
                ("outcomes", "unmet"),
            ]),
        ));
    }
    // The versions of the Rule Set that every seeded check binds, over the whole period.
    reads.push(uri(
        "/v1/reports/rule-set-versions",
        renamed(set, ["rule_set_source", "rule_set_path", "rule_set_id"])
            .into_iter()
            .chain([("from", first.as_str()), ("to", last.as_str())]),
    ));
    // The seeded history changes state until a week before the epoch, so the shorter period ends
    // there.
    let history_end = crate::dataset::epoch().date_naive() - chrono::TimeDelta::days(5);
    let month = (history_end - chrono::TimeDelta::days(29)).to_string();
    let history_end = history_end.to_string();
    for (from, to) in [
        (first.as_str(), last.as_str()),
        (month.as_str(), history_end.as_str()),
    ] {
        reads.push(uri(
            "/v1/reports/state-changes",
            [("all", "true"), ("from", from), ("to", to)],
        ));
    }
    let quarter = (last_day - chrono::TimeDelta::days(89)).to_string();
    for report in ["/v1/reports/releases", "/v1/reports/deployments"] {
        reads.push(uri(
            report,
            [
                ("all", "true"),
                ("from", quarter.as_str()),
                ("to", last.as_str()),
            ],
        ));
    }
    let today = chrono::Utc::now().date_naive().to_string();
    reads.push(uri(
        "/v1/reports/point-in-time",
        [("repository", repository), ("date", today.as_str())],
    ));
    reads
}

/// The overview filtered by an assignment of the policy with one outcome, by a class and by a custom
/// property, and with each of its additions.
fn overview_reads(source: &str) -> Vec<String> {
    let assignment = [
        ("policy_source", source),
        ("policy_path", "."),
        ("policy_ref", "refs/heads/main"),
        ("assignment", "0"),
        ("outcome", "met"),
    ];
    vec![
        uri("/v1/repositories/overview", assignment),
        uri("/v1/repositories/overview", class_filter(source)),
        uri("/v1/repositories/overview", TIER),
        uri("/v1/repositories/overview", [("verdict", "true")]),
        uri("/v1/repositories/overview", [("policy_changes", "true")]),
    ]
}

/// The gold tier of the dataset's custom property `tier`, which a third of all repositories have.
const TIER: [(&str, &str); 2] = [("property", "tier"), ("value", "gold")];

/// The class `class-00` of the bound policy, the repositories of its owner with the gold tier.
fn class_filter(source: &str) -> [(&'static str, &str); 4] {
    [
        ("class_source", source),
        ("class_path", "."),
        ("class_ref", "refs/heads/main"),
        ("class_id", "class-00"),
    ]
}

/// The read of the current state of the policy that `history`, the registration
/// history of its source, names.
async fn policy_version_read(router: &Router, history: &str) -> Result<String> {
    let registrations: Value = serde_json::from_slice(&get(router, history).await?)?;
    let Some(current) = registrations["current"].as_str() else {
        anyhow::bail!("the registration history of the bound policy has no current state");
    };
    let detail = history.replacen(
        "/v1/policy-registrations?",
        "/v1/policy-registrations/detail?",
        1,
    );
    let selection = Serializer::new(String::new())
        .append_pair("registration", current)
        .finish();
    Ok(format!("{detail}&{selection}"))
}

/// The read of `report`, the rule effectiveness report of the owner, with the series of the rule
/// that failed most there.
async fn rule_series_read(router: &Router, report: &str) -> Result<String> {
    let ranked: Value = serde_json::from_slice(&get(router, report).await?)?;
    let entry = &ranked["failed"]["entries"][0];
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let rule = &entry["rule"];
    let (Some(source), Some(path), Some(id), Some(version), Some(point)) = (
        text(&rule["source"]),
        text(&rule["path"]),
        text(&rule["id"]),
        text(&rule["version"]),
        text(&entry["execution_point"]),
    ) else {
        anyhow::bail!("the rule effectiveness report of the owner lists no failed rule");
    };
    let selection = Serializer::new(String::new())
        .extend_pairs([
            ("rule_source", source),
            ("rule_path", path),
            ("rule_id", id),
            ("rule_version", version),
            ("execution_point", point),
        ])
        .finish();
    Ok(format!("{report}&{selection}"))
}

/// Where the rule with the most failures in every visible repository failed, over the longest
/// period of the reports, in all its versions and at every execution point.
async fn rule_failures_read(router: &Router) -> Result<String> {
    let last = crate::dataset::epoch().date_naive() + chrono::TimeDelta::days(34);
    let first = (last - chrono::TimeDelta::days(399)).to_string();
    let last = last.to_string();
    let period = [("from", first.as_str()), ("to", last.as_str())];
    let report = uri(
        "/v1/reports/rule-effectiveness",
        [("all", "true")].into_iter().chain(period),
    );
    let ranked: Value = serde_json::from_slice(&get(router, &report).await?)?;
    let rule = &ranked["failed"]["entries"][0]["rule"];
    let (Some(source), Some(path), Some(id)) = (
        rule["source"].as_str(),
        rule["path"].as_str(),
        rule["id"].as_str(),
    ) else {
        anyhow::bail!("the rule effectiveness report of every repository lists no failed rule");
    };
    Ok(uri(
        "/v1/rules/failures",
        [
            ("rule_source", source),
            ("rule_path", path),
            ("rule_id", id),
        ]
        .into_iter()
        .chain(period),
    ))
}

/// A page of the attestation list filtered by the rule with the most results and by one with few
/// among those that the rule effectiveness report of every visible repository lists over the
/// longest period of the reports.
async fn rule_list_reads(router: &Router) -> Result<Vec<String>> {
    let last = crate::dataset::epoch().date_naive() + chrono::TimeDelta::days(34);
    let first = (last - chrono::TimeDelta::days(399)).to_string();
    let last = last.to_string();
    let report = uri(
        "/v1/reports/rule-effectiveness",
        [
            ("all", "true"),
            ("from", first.as_str()),
            ("to", last.as_str()),
        ],
    );
    let ranked: Value = serde_json::from_slice(&get(router, &report).await?)?;
    let mut runs: std::collections::BTreeMap<(String, String, String), i64> =
        std::collections::BTreeMap::new();
    for list in ["failed", "never_failed"] {
        for entry in ranked[list]["entries"].as_array().into_iter().flatten() {
            let rule = &entry["rule"];
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            *runs
                .entry((
                    text(&rule["source"]),
                    text(&rule["path"]),
                    text(&rule["id"]),
                ))
                .or_default() += entry["runs"].as_i64().unwrap_or_default();
        }
    }
    let most = runs.iter().max_by_key(|(_, runs)| **runs);
    let fewest = runs.iter().min_by_key(|(_, runs)| **runs);
    let (Some((most, _)), Some((fewest, _))) = (most, fewest) else {
        anyhow::bail!("the rule effectiveness report of every repository lists no rule");
    };
    Ok([most, fewest]
        .into_iter()
        .map(|(source, path, id)| {
            uri(
                "/v1/attestations",
                [
                    ("rule_source", source.as_str()),
                    ("rule_path", path.as_str()),
                    ("rule_id", id.as_str()),
                    ("limit", "100"),
                ],
            )
        })
        .collect())
}

/// The values of a scope under the parameter names of the reports.
fn renamed<'a>(
    scope: &[(&str, &'a str); 3],
    names: [&'static str; 3],
) -> [(&'static str, &'a str); 3] {
    [
        (names[0], scope[0].1),
        (names[1], scope[1].1),
        (names[2], scope[2].1),
    ]
}

/// The first repository of the overview with a policy summary, so that the policy read of one
/// repository evaluates Rule Sets in force.
/// The verdict of the commit of the newest check of a repository of which its policies require Rule
/// Sets today.
async fn commit_verdict_read(router: &Router) -> Result<String> {
    let overview: Value = serde_json::from_slice(&get(router, "/v1/repositories/overview").await?)?;
    let (repository, commit) = overview["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| !entry["policy"].is_null())
        .find_map(|entry| {
            Some((
                entry["repository"].as_str()?,
                entry["latest_check"]["commit"].as_str()?,
            ))
        })
        .context("no repository with a policy summary has a check attestation")?;
    Ok(uri(
        "/v1/repositories/commit-verdict",
        [("repository", repository), ("commit", commit)],
    ))
}

async fn required_repository(router: &Router) -> Result<String> {
    let overview: Value = serde_json::from_slice(&get(router, "/v1/repositories/overview").await?)?;
    overview["repositories"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| !entry["policy"].is_null()))
        .and_then(|entry| entry["repository"].as_str())
        .map(str::to_owned)
        .context("no repository of the overview has a policy summary")
}

enum Cursor {
    Id,
    Release,
    Registry,
}

impl Cursor {
    fn encode(&self, last: &Value) -> Result<String> {
        Ok(match self {
            Self::Id => match &last["id"] {
                Value::String(id) => id.clone(),
                Value::Number(id) => id.to_string(),
                _ => anyhow::bail!("the page entry has no cursor ID"),
            },
            Self::Release => json!({
                "repository": last["repository"],
                "version": last["version"]
            })
            .to_string(),
            Self::Registry => json!({
                "source": last["source"],
                "path": last["path"],
                "id": last["id"],
                "version": last["version"],
                "scan": last["scan"]
            })
            .to_string(),
        })
    }
}

fn uri<'a>(path: &str, query: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let encoded = Serializer::new(String::new()).extend_pairs(query).finish();
    format!("{path}?{encoded}")
}

/// The overview filtered by one outcome, which has entries only if the fixture gives a repository
/// that outcome.
pub fn may_be_empty(uri: &str) -> bool {
    uri.starts_with("/v1/repositories/overview?") && uri.contains("outcome=")
}

/// The array elements at any depth of a response, which show whether a read found anything.
pub fn entries(value: &Value) -> usize {
    // A count read answers with nothing but the number of the records it counts.
    if let Some(total) = value
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("total"))
        .and_then(Value::as_u64)
    {
        return usize::try_from(total).unwrap_or(usize::MAX);
    }
    match value {
        Value::Array(items) => items.len() + items.iter().map(entries).sum::<usize>(),
        Value::Object(fields) => fields.values().map(entries).sum(),
        _ => 0,
    }
}

pub async fn get(router: &Router, uri: &str) -> Result<axum::body::Bytes> {
    let (status, body) = fetch(router, uri).await?;
    ensure!(status.is_success(), "GET {uri} returned {status}");
    Ok(body)
}

pub async fn fetch(router: &Router, uri: &str) -> Result<(StatusCode, axum::body::Bytes)> {
    let response = router
        .clone()
        .oneshot(
            Request::get(uri)
                .header("x-viewer-id", "1")
                .body(body::Body::empty())?,
        )
        .await?;
    let status = response.status();
    Ok((
        status,
        body::to_bytes(response.into_body(), usize::MAX).await?,
    ))
}
