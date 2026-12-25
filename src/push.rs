use crate::attestation::{RunId, valid_commit};
use crate::delivery::{deserialize_delivery_id, deserialize_received_at};
use crate::repository_identity::RepositoryIdentity;
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer};
use uuid::Uuid;

const MAX_REF_UPDATES: usize = 20;
const MAX_COMMITS: usize = 100;
const MAX_RUNS_PER_COMMIT: usize = 100;
const MAX_RUNS: usize = 1_000;

/// A push record as the gateway forwards it (`POST /v1/pushes`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Push {
    #[serde(deserialize_with = "RepositoryIdentity::deserialize_ingest")]
    pub repository: RepositoryIdentity,
    pub sender: String,
    #[serde(default, deserialize_with = "present")]
    pub run_id: Option<RunId>,
    pub ref_updates: Vec<RefUpdate>,
    pub commits: Vec<PushedCommit>,
    pub truncated: bool,
    #[serde(default, deserialize_with = "deserialize_received_at")]
    pub received_at: Option<DateTime<Utc>>,
    #[serde(default, deserialize_with = "deserialize_delivery_id")]
    pub delivery_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RefUpdate {
    #[serde(rename = "ref")]
    pub name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub old: Option<String>,
    pub new: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PushedCommit {
    pub commit: String,
    pub run_ids: Vec<RunId>,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn valid_text(value: &str) -> bool {
    !value.is_empty() && !value.contains('\0')
}

impl Push {
    pub fn parse(body: &[u8]) -> Result<Self> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected a JSON object"
        );
        let push: Self = serde_json::from_slice(body)?;
        ensure!(valid_text(&push.sender), "invalid sender");
        ensure!(
            (1..=MAX_REF_UPDATES).contains(&push.ref_updates.len()),
            "invalid ref update count"
        );
        for update in &push.ref_updates {
            ensure!(valid_text(&update.name), "invalid ref");
            ensure!(
                update.old.as_deref().is_none_or(valid_commit) && valid_commit(&update.new),
                "invalid ref update object ID"
            );
        }
        ensure!(
            (1..=MAX_COMMITS).contains(&push.commits.len()),
            "invalid commit count"
        );
        for pushed in &push.commits {
            ensure!(valid_commit(&pushed.commit), "invalid pushed commit");
            ensure!(
                pushed.run_ids.len() <= MAX_RUNS_PER_COMMIT,
                "invalid run ID count"
            );
        }
        ensure!(
            push.commits
                .iter()
                .map(|pushed| pushed.run_ids.len())
                .sum::<usize>()
                <= MAX_RUNS,
            "invalid total run ID count"
        );
        Ok(push)
    }
}
