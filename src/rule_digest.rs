use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Project validated rule metadata into the ledger's digest contract (CON-0005).
#[derive(Serialize)]
pub struct RuleDigestInput<'a> {
    pub source: &'a str,
    pub path: &'a str,
    pub id: &'a str,
    pub version: &'a str,
    #[serde(flatten)]
    pub kind: RuleKind<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<&'a Map<String, Value>>,
}

#[derive(Serialize)]
pub struct RuleDigestV2Input<'a> {
    #[serde(flatten)]
    pub metadata: RuleDigestInput<'a>,
    pub definition: &'a Map<String, Value>,
    pub files: &'a Map<String, Value>,
    pub shared_files: &'a Map<String, Value>,
}

/// Project a validated Rule Set definition into the digest contract of CON-0009.
#[derive(Serialize)]
pub struct RuleSetDigestInput<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<&'a Map<String, Value>>,
    pub definition: &'a Map<String, Value>,
    pub members: Vec<MemberDigestInput<'a>>,
}

#[derive(Serialize)]
pub struct MemberDigestInput<'a> {
    pub source: &'a str,
    pub path: &'a str,
    pub id: &'a str,
    pub version: &'a str,
    pub digest: &'a str,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_points: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_change_triggers: Option<bool>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum RuleKind<'a> {
    Check,
    Review { blocking: bool, prompt: &'a str },
}

/// Calculate the version 1 rule digest. Reject unsupported knowledge values
/// and object keys that collide after line ending normalization.
pub fn rule_digest(input: &RuleDigestInput<'_>) -> Result<String> {
    let canonical = canonicalize(serde_json::to_value(input)?, false)?;
    let bytes = serde_json::to_vec(&canonical)?;
    Ok(sha256_digest(&bytes))
}

/// Calculate the version 2 digest over the metadata, definition and file maps.
pub fn rule_digest_v2(input: &RuleDigestV2Input<'_>) -> Result<String> {
    digest_v2(input)
}

/// Calculate the version 2 digest of a Rule Set over its definition, knowledge and members.
pub fn rule_set_digest(input: &RuleSetDigestInput<'_>) -> Result<String> {
    digest_v2(input)
}

pub(crate) fn digest_v2(input: &impl Serialize) -> Result<String> {
    let canonical = canonicalize(serde_json::to_value(input)?, true)?;
    let bytes = serde_json::to_vec(&canonical)?;
    Ok(format!("v2:sha256:{}", hex(&Sha256::digest(bytes))))
}

fn sha256_digest(bytes: &[u8]) -> String {
    format!("v1:sha256:{}", hex(&Sha256::digest(bytes)))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn canonicalize(value: Value, integers: bool) -> Result<Value> {
    match value {
        Value::String(string) => Ok(Value::String(normalize_line_endings(&string))),
        Value::Bool(_) => Ok(value),
        Value::Number(ref number) if integers && number.is_i64() => Ok(value),
        Value::Array(items) => Ok(Value::Array(
            items
                .into_iter()
                .map(|item| canonicalize(item, integers))
                .collect::<Result<_>>()?,
        )),
        Value::Object(members) => {
            // Order normalized keys even if serde_json's preserve_order feature is enabled.
            let mut sorted = BTreeMap::new();
            for (key, value) in members {
                let key = normalize_line_endings(&key);
                let previous = sorted.insert(key, canonicalize(value, integers)?);
                ensure!(
                    previous.is_none(),
                    "duplicate rule digest key after line ending normalization"
                );
            }
            Ok(Value::Object(sorted.into_iter().collect()))
        }
        Value::Null | Value::Number(_) => bail!("unsupported rule digest value"),
    }
}

pub(crate) fn normalize_line_endings(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}
