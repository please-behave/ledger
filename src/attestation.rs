use crate::contract::{Contract, is_valid, parse_schema, validator};
use crate::delivery::{deserialize_delivery_id, deserialize_received_at};
use crate::repository_identity::RepositoryIdentity;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, de::Error};
use serde_json::Value;
use std::sync::LazyLock;
use uuid::Uuid;

// The indexed fields must fit a PostgreSQL B-tree entry even in UTF-8.
const MAX_RULE_SOURCE_CHARS: usize = 256;
const MAX_RULE_PATH_CHARS: usize = 256;
const MAX_RULE_ID_CHARS: usize = 128;
const MAX_RULE_VERSION_CHARS: usize = 64;
const MAX_RULE_DIGEST_CHARS: usize = 128;
const MAX_RESULT_ID_CHARS: usize = 512;
const MAX_DURATION_MS: i32 = 86_400_000;
const MAX_AGENT_CHARS: usize = 256;
const MAX_CONTEXT_CHARS: usize = 128;
const MAX_CI_RUN_URL_CHARS: usize = 2048;

static BOUND_RULE_SETS_VALIDATOR: Contract = LazyLock::new(|| {
    let schema = parse_schema(include_str!(
        "../why/contracts/ingest/attestation.schema.json"
    ))?;
    validator(&schema["$defs"]["boundRuleSets"])
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub sender: String,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub auth_method: Option<AuthMethod>,
    #[serde(default, deserialize_with = "deserialize_ci_run_url")]
    pub ci_run_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_received_at")]
    pub received_at: Option<DateTime<Utc>>,
    #[serde(default, deserialize_with = "deserialize_delivery_id")]
    pub delivery_id: Option<Uuid>,
    pub attestation: Attestation,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    ApiKey,
    GithubOidc,
}

impl AuthMethod {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::GithubOidc => "github_oidc",
        }
    }
}

pub(crate) fn valid_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    pub schema_version: i32,
    #[serde(deserialize_with = "RepositoryIdentity::deserialize_ingest")]
    pub repository: RepositoryIdentity,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub commit: Option<String>,
    #[serde(default, deserialize_with = "deserialize_agent")]
    pub agent: Option<String>,
    #[serde(default, deserialize_with = "deserialize_context")]
    pub context: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub run_id: Option<RunId>,
    pub execution_points: Vec<String>,
    #[serde(
        default = "empty_rule_sets",
        deserialize_with = "deserialize_rule_sets"
    )]
    pub rule_sets: Value,
    pub overall: Overall,
    pub results: Vec<RuleResult>,
}

#[derive(Clone, Copy)]
pub struct RunId(pub Uuid);

impl<'de> Deserialize<'de> for RunId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.len() != 36 {
            return Err(D::Error::custom("expected a hyphenated UUID"));
        }
        Uuid::parse_str(&value).map(Self).map_err(D::Error::custom)
    }
}

fn empty_rule_sets() -> Value {
    Value::Array(Vec::new())
}

fn deserialize_rule_sets<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    let rule_sets = Value::deserialize(deserializer)?;
    if is_valid(&BOUND_RULE_SETS_VALIDATOR, &rule_sets).map_err(D::Error::custom)? {
        Ok(rule_sets)
    } else {
        Err(D::Error::custom("invalid bound Rule Sets"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleResult {
    #[serde(deserialize_with = "deserialize_result_id")]
    pub id: String,
    pub kind: Kind,
    pub status: Status,
    #[serde(default, deserialize_with = "deserialize_rule")]
    pub rule: Option<RuleMetadata>,
    #[serde(default, deserialize_with = "deserialize_duration_ms")]
    pub duration_ms: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleMetadata {
    pub source: String,
    pub path: String,
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub digest: Option<String>,
}

fn deserialize_present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// An absolute `https` address with a host, without whitespace or control characters, of at most
/// 2,048 characters.
fn deserialize_ci_run_url<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let address = String::deserialize(deserializer)?;
    let host_starts = address
        .strip_prefix("https://")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|first| !matches!(first, '/' | '?' | '#'));
    let printable = !address
        .chars()
        .any(|character| character.is_whitespace() || character.is_control());
    if host_starts && printable && bounded_text(&address, MAX_CI_RUN_URL_CHARS) {
        Ok(Some(address))
    } else {
        Err(D::Error::custom("invalid CI run address"))
    }
}

fn deserialize_result_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let id = String::deserialize(deserializer)?;
    if !bounded_text(&id, MAX_RESULT_ID_CHARS) {
        return Err(D::Error::custom("invalid result ID"));
    }
    Ok(id)
}

fn deserialize_duration_ms<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<i32>, D::Error> {
    let duration = i32::deserialize(deserializer)?;
    if (0..=MAX_DURATION_MS).contains(&duration) {
        Ok(Some(duration))
    } else {
        Err(D::Error::custom("invalid duration_ms"))
    }
}

fn deserialize_agent<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    deserialize_bounded(deserializer, MAX_AGENT_CHARS, "invalid agent")
}

fn deserialize_context<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    deserialize_bounded(deserializer, MAX_CONTEXT_CHARS, "invalid context")
}

fn deserialize_bounded<'de, D: Deserializer<'de>>(
    deserializer: D,
    max_chars: usize,
    message: &'static str,
) -> Result<Option<String>, D::Error> {
    let text = String::deserialize(deserializer)?;
    if bounded_text(&text, max_chars) {
        Ok(Some(text))
    } else {
        Err(D::Error::custom(message))
    }
}

fn deserialize_rule<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RuleMetadata>, D::Error> {
    let rule = RuleMetadata::deserialize(deserializer)?;
    let valid_version_and_digest = match (&rule.version, &rule.digest) {
        (None, None) => true,
        (Some(version), Some(digest)) => {
            valid_version(version) && bounded_text(digest, MAX_RULE_DIGEST_CHARS)
        }
        _ => false,
    };
    if valid_rule_identity(&rule.source, &rule.path, &rule.id) && valid_version_and_digest {
        Ok(Some(rule))
    } else {
        Err(D::Error::custom("invalid rule metadata"))
    }
}

pub(crate) fn valid_rule_identity(source: &str, path: &str, id: &str) -> bool {
    bounded_text(source, MAX_RULE_SOURCE_CHARS)
        && bounded_text(path, MAX_RULE_PATH_CHARS)
        && bounded_text(id, MAX_RULE_ID_CHARS)
}

fn bounded_text(value: &str, max_chars: usize) -> bool {
    !value.is_empty() && value.chars().nth(max_chars).is_none() && !value.contains('\0')
}

pub(crate) fn valid_version(version: &str) -> bool {
    let valid_component = |part: &str| {
        !part.is_empty()
            && (part == "0" || !part.starts_with('0'))
            && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    let mut parts = version.split('.');
    version.len() <= MAX_RULE_VERSION_CHARS
        && parts.next().is_some_and(valid_component)
        && parts.next().is_some_and(valid_component)
        && parts.next().is_none_or(valid_component)
        && parts.next().is_none()
}

#[derive(Clone, Copy, Deserialize)]
pub enum Overall {
    #[serde(rename = "PASS")]
    Pass,
    #[serde(rename = "FAIL")]
    Fail,
    #[serde(rename = "ERROR")]
    Error,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Check,
    Review,
    Integrity,
}

#[derive(Clone, Copy, Deserialize)]
pub enum Status {
    #[serde(rename = "PASS")]
    Pass,
    #[serde(rename = "FAIL")]
    Fail,
    #[serde(rename = "ERROR")]
    Error,
    #[serde(rename = "NOT_RUN")]
    NotRun,
    #[serde(rename = "WARN")]
    Warn,
}

impl Overall {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Error => "ERROR",
        }
    }
}

impl Kind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Review => "review",
            Self::Integrity => "integrity",
        }
    }
}

impl Status {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Error => "ERROR",
            Self::NotRun => "NOT_RUN",
            Self::Warn => "WARN",
        }
    }
}
