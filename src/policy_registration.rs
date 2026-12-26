use crate::config::PolicyLimits;
use crate::contract::{Contract, is_valid, parse_schema};
use crate::registration::parse_unique_integer_json;
use crate::repository_identity::RepositoryIdentity;
use crate::rule_digest::{digest_v2, normalize_line_endings};
use crate::rule_set_registration::valid_source;
use anyhow::{Result, anyhow, ensure};
use jsonschema::{Registry, Validator};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

const SCHEMA_BASE: &str = "https://ledger.invalid/ingest/";
const REGISTRATION_SCHEMA: &str = "policy-registration.schema.json";

static VALIDATOR: Contract = LazyLock::new(|| policy_validator(""));
static SOURCE_VALIDATOR: Contract = LazyLock::new(|| policy_validator("#/$defs/source"));

fn policy_validator(fragment: &str) -> Result<Validator> {
    policy_contract(&format!("{REGISTRATION_SCHEMA}{fragment}"))
}

pub(crate) fn policy_contract(reference: &str) -> Result<Validator> {
    let schemas = [
        (
            REGISTRATION_SCHEMA,
            include_str!("../why/contracts/ingest/policy-registration.schema.json"),
        ),
        (
            "policy-document.schema.json",
            include_str!("../why/contracts/ingest/policy-document.schema.json"),
        ),
        (
            "rule-set-registration.schema.json",
            include_str!("../why/contracts/ingest/rule-set-registration.schema.json"),
        ),
        (
            "policy-bindings.schema.json",
            include_str!("../why/contracts/ingest/policy-bindings.schema.json"),
        ),
        (
            "repository-monitoring.schema.json",
            include_str!("../why/contracts/ingest/repository-monitoring.schema.json"),
        ),
        (
            "platform-sync.schema.json",
            include_str!("../why/contracts/ingest/platform-sync.schema.json"),
        ),
    ];
    let mut registry = Registry::new();
    for (name, schema) in schemas {
        registry = registry.add(format!("{SCHEMA_BASE}{name}"), parse_schema(schema)?)?;
    }
    let registry = registry.prepare()?;
    jsonschema::options()
        .with_registry(&registry)
        .should_validate_formats(true)
        .build(&json!({"$ref": format!("{SCHEMA_BASE}{reference}")}))
        .map_err(|error| anyhow!("invalid bundled policy schema: {error}"))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PolicySource {
    pub source: RepositoryIdentity,
    pub path: String,
    #[serde(rename = "ref")]
    pub branch_ref: String,
}

impl PolicySource {
    pub fn is_valid(&self) -> Result<bool> {
        Ok(is_valid(&SOURCE_VALIDATOR, &serde_json::to_value(self)?)? && self.valid_identity())
    }

    pub(crate) fn valid_identity(&self) -> bool {
        valid_source(&self.source) && valid_branch_ref(&self.branch_ref)
    }
}

#[derive(Deserialize)]
pub(crate) struct PolicyRequest {
    pub sender: String,
    #[serde(rename = "ref")]
    pub branch_ref: String,
    pub policies: Vec<Policy>,
}

#[derive(Deserialize)]
pub(crate) struct Policy {
    pub source: String,
    pub path: String,
    pub commit: String,
    pub version: Option<String>,
    pub document: PolicyDocument,
}

#[derive(Deserialize, Serialize)]
pub struct PolicyDocument {
    kind: String,
    format: u64,
    #[serde(flatten)]
    body: PolicyBody,
}

impl PolicyDocument {
    pub(crate) fn body(&self) -> &PolicyBody {
        &self.body
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct PolicyBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    pub(crate) classes: BTreeMap<String, Class>,
    pub(crate) assignments: Vec<Assignment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) waivers: Vec<Waiver>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Class {
    All,
    Attribute { name: String, values: Vec<String> },
    Repositories { repositories: Vec<String> },
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct Assignment {
    pub(crate) rule_set: RuleSetIdentity,
    pub(crate) classes: Vec<String>,
    pub(crate) stages: Vec<Stage>,
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct Waiver {
    pub(crate) repository: String,
    pub(crate) rule_set: RuleSetIdentity,
    pub(crate) reason: String,
    pub(crate) expires: String,
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct RuleSetIdentity {
    pub(crate) source: String,
    pub(crate) path: String,
    pub(crate) id: String,
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct Stage {
    pub(crate) date: String,
    pub(crate) minimum_version: String,
}

impl PolicyRequest {
    pub fn parse(body: &[u8], limits: &PolicyLimits) -> Result<(Self, Vec<String>)> {
        let json = parse_unique_integer_json(body)?;
        ensure!(is_valid(&VALIDATOR, &json)?, "invalid policy registration");
        let request: Self = serde_json::from_value(json)?;
        ensure!(
            valid_source(&request.sender) && valid_branch_ref(&request.branch_ref),
            "invalid policy sender or branch ref"
        );
        ensure!(
            request.policies.len() <= limits.policies,
            "too many policies in the batch"
        );
        let digests = request
            .policies
            .iter()
            .map(|policy| policy.digest(&request.sender, limits))
            .collect::<Result<_>>()?;
        Ok((request, digests))
    }
}

impl Policy {
    fn digest(&self, sender: &str, limits: &PolicyLimits) -> Result<String> {
        let document = &self.document.body;
        ensure!(self.source == sender, "policy source differs from sender");
        ensure!(
            self.version.as_deref().map(version_parts)
                == document.version.as_deref().map(version_parts),
            "policy document version differs from registration"
        );
        ensure!(
            document.classes.len() <= limits.classes
                && document.assignments.len() <= limits.assignments
                && document
                    .assignments
                    .iter()
                    .map(|item| item.stages.len())
                    .sum::<usize>()
                    <= limits.stages
                && document.waivers.len() <= limits.waivers,
            "policy exceeds the document bounds"
        );
        document.canonical_digest(limits)
    }
}

impl PolicyBody {
    fn canonical_digest(&self, limits: &PolicyLimits) -> Result<String> {
        let mut canonical = self.clone();
        if let Some(version) = &self.version {
            let [major, minor, patch] = version_parts(version);
            if patch == "0" {
                canonical.version = Some(format!("{major}.{minor}"));
            }
        }
        for class in canonical.classes.values_mut() {
            match class {
                Class::All => {}
                Class::Attribute { values, .. } => {
                    values.sort_by_cached_key(|value| normalize_line_endings(value));
                }
                Class::Repositories { repositories } => {
                    ensure!(
                        repositories.len() <= limits.repositories
                            && repositories
                                .iter()
                                .all(|repository| valid_source(repository)),
                        "invalid repository list"
                    );
                    repositories.sort_unstable();
                }
            }
        }
        for assignment in &mut canonical.assignments {
            assignment.canonicalize(&self.classes)?;
        }
        canonical.assignments.sort_unstable();
        for waiver in &mut canonical.waivers {
            ensure!(
                valid_source(&waiver.repository) && valid_source(&waiver.rule_set.source),
                "invalid waiver repository or Rule Set source"
            );
            waiver.rule_set.path = normalize_line_endings(&waiver.rule_set.path);
        }
        let mut waived = BTreeSet::new();
        ensure!(
            canonical.waivers.iter().all(|waiver| {
                waived.insert((
                    RepositoryIdentity::new(&waiver.repository),
                    &waiver.rule_set,
                ))
            }),
            "a policy waives a repository and Rule Set at most once"
        );
        canonical.waivers.sort_unstable();
        digest_v2(&canonical)
    }
}

impl Assignment {
    fn canonicalize(&mut self, classes: &BTreeMap<String, Class>) -> Result<()> {
        ensure!(
            valid_source(&self.rule_set.source),
            "invalid Rule Set source"
        );
        ensure!(
            self.classes.iter().all(|class| classes.contains_key(class)),
            "assignment references an undeclared class"
        );
        self.rule_set.path = normalize_line_endings(&self.rule_set.path);
        self.classes.sort_unstable();
        self.stages.sort_unstable();
        ensure!(
            self.stages.windows(2).all(|pair| {
                pair[0].date < pair[1].date
                    && compare_versions(&pair[0].minimum_version, &pair[1].minimum_version)
                        != Ordering::Greater
            }),
            "policy stage dates must be unique and minimum versions must not decrease"
        );
        Ok(())
    }
}

pub(crate) fn version_parts(version: &str) -> [&str; 3] {
    let mut parts = version.split('.');
    std::array::from_fn(|_| parts.next().unwrap_or("0"))
}

fn compare_versions(left: &str, right: &str) -> Ordering {
    version_parts(left)
        .map(|part| (part.len(), part))
        .cmp(&version_parts(right).map(|part| (part.len(), part)))
}

fn valid_branch_ref(reference: &str) -> bool {
    let Some(branch) = reference.strip_prefix("refs/heads/") else {
        return false;
    };
    !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch.contains(['~', '^', ':', '?', '*', '[', '\\'])
        && !branch
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        && branch.split('/').all(|part| {
            !part.is_empty() && !part.starts_with('.') && part.strip_suffix(".lock").is_none()
        })
}
