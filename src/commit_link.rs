use crate::attestation::{RunId, valid_commit};
use crate::repository_identity::RepositoryIdentity;
use anyhow::{Result, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitLink {
    pub repository: RepositoryIdentity,
    pub commit: String,
    pub run_ids: Vec<RunId>,
    pub sender: String,
}

impl CommitLink {
    pub fn parse(body: &[u8]) -> Result<Self> {
        ensure!(
            body.trim_ascii_start().starts_with(b"{"),
            "expected a JSON object"
        );
        let link: Self = serde_json::from_slice(body)?;
        for value in [link.repository.as_str(), &link.sender] {
            ensure!(
                !value.is_empty() && !value.contains('\0'),
                "invalid repository or sender"
            );
        }
        ensure!(valid_commit(&link.commit), "invalid linked commit");
        ensure!(
            (1..=100).contains(&link.run_ids.len()),
            "invalid run ID count"
        );
        Ok(link)
    }
}
