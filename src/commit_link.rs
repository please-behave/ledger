use crate::attestation::{RunId, valid_commit};
use crate::delivery::{deserialize_delivery_id, deserialize_received_at};
use crate::repository_identity::RepositoryIdentity;
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitLink {
    #[serde(deserialize_with = "RepositoryIdentity::deserialize_ingest")]
    pub repository: RepositoryIdentity,
    pub commit: String,
    pub run_ids: Vec<RunId>,
    pub sender: String,
    /// Checked and otherwise unused: repeating a link changes nothing.
    #[serde(
        rename = "received_at",
        default,
        deserialize_with = "deserialize_received_at"
    )]
    _received_at: Option<DateTime<Utc>>,
    #[serde(
        rename = "delivery_id",
        default,
        deserialize_with = "deserialize_delivery_id"
    )]
    _delivery_id: Option<Uuid>,
}

impl CommitLink {
    pub fn parse(body: &[u8]) -> Result<Self> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected a JSON object"
        );
        let link: Self = serde_json::from_slice(body)?;
        ensure!(
            !link.sender.is_empty() && !link.sender.contains('\0'),
            "invalid sender"
        );
        ensure!(valid_commit(&link.commit), "invalid linked commit");
        ensure!(
            (1..=100).contains(&link.run_ids.len()),
            "invalid run ID count"
        );
        Ok(link)
    }
}
