use crate::contract::{Contract, is_valid, parse_schema, validator};
use crate::registration::{Outcome, RegistrationJson};
use anyhow::{Result, ensure};
use axum::http::uri::Authority;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::sync::LazyLock;

static VALIDATOR: Contract = LazyLock::new(|| {
    validator(&parse_schema(include_str!(
        "../why/contracts/ingest/rule-set-registration.schema.json"
    ))?)
});

#[derive(Deserialize)]
pub(crate) struct RuleSetRequest {
    pub sender: String,
    pub commit: String,
    pub sets: Vec<RuleSet>,
}

#[derive(Deserialize)]
pub(crate) struct RuleSet {
    pub source: String,
    pub path: String,
    pub id: String,
    pub version: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub knowledge: Option<Box<RawValue>>,
    pub members: Vec<Member>,
}

// Field order defines the member-list digest (CON-0009). The member facts stay outside it (DEC-0006).
#[derive(Deserialize, Serialize)]
pub(crate) struct Member {
    source: String,
    path: String,
    id: String,
    version: String,
    digest: String,
    enabled: bool,
    #[serde(default, skip_serializing)]
    execution_points: Option<Vec<String>>,
    #[serde(default, skip_serializing)]
    file_change_triggers: Option<bool>,
}

#[derive(Serialize)]
struct MemberFacts<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_points: &'a Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_change_triggers: &'a Option<bool>,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum SetOutcome {
    InvalidMembers {
        failures: Vec<MemberFailure>,
    },
    #[serde(untagged)]
    Registered(Outcome),
}

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct MemberFailure {
    member_index: i64,
    reason: FailureReason,
}

#[derive(Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
enum FailureReason {
    Unregistered,
    DigestMismatch,
}

impl RuleSet {
    // One entry per member in list order, or none when no member carries a fact.
    pub fn member_facts(&self) -> Result<Option<String>, serde_json::Error> {
        let carries_facts = self.members.iter().any(|member| {
            member.execution_points.is_some() || member.file_change_triggers.is_some()
        });
        if !carries_facts {
            return Ok(None);
        }
        let facts: Vec<_> = self
            .members
            .iter()
            .map(|member| MemberFacts {
                execution_points: &member.execution_points,
                file_change_triggers: &member.file_change_triggers,
            })
            .collect();
        serde_json::to_string(&facts).map(Some)
    }
}

impl RuleSetRequest {
    pub fn parse(body: &[u8]) -> Result<Self> {
        let RegistrationJson(document) = serde_json::from_slice(body)?;
        ensure!(
            is_valid(&VALIDATOR, &document)?,
            "invalid Rule Set registration"
        );
        // Decode the original bytes so the knowledge document can be stored verbatim.
        let request: Self = serde_json::from_slice(body)?;
        ensure!(
            request.sets.iter().all(|set| {
                valid_source(&set.source)
                    && set
                        .members
                        .iter()
                        .all(|member| valid_source(&member.source))
            }),
            "invalid Git source"
        );
        Ok(request)
    }
}

fn valid_source(source: &str) -> bool {
    source.split_once('/').is_some_and(|(host, _)| {
        host.parse::<Authority>()
            .is_ok_and(|authority| authority.host() == host)
    })
}
