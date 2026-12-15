use crate::attestation::{AuthMethod, valid_commit};
use crate::registration::JsonObject;
use crate::repository_identity::RepositoryIdentity;
use anyhow::{Result, ensure};
use serde::Deserialize;

// Indexed text must fit in a PostgreSQL B-tree entry even in UTF-8.
const MAX_KEY_PART_CHARS: usize = 256;

pub(crate) fn valid_release_key_part(part: &str) -> bool {
    !part.is_empty() && !part.contains('\0') && part.chars().nth(MAX_KEY_PART_CHARS).is_none()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseFact {
    pub repository: RepositoryIdentity,
    pub version: String,
    pub commit: String,
    pub sender: String,
    pub auth_method: AuthMethod,
}

impl ReleaseFact {
    pub fn parse(body: &[u8]) -> Result<Self> {
        let JsonObject(fact) = serde_json::from_slice::<JsonObject<Self>>(body)?;
        for part in [fact.repository.as_str(), &fact.version] {
            ensure!(
                valid_release_key_part(part),
                "invalid repository or version"
            );
        }
        ensure!(valid_commit(&fact.commit), "invalid release commit");
        ensure!(
            !fact.sender.is_empty() && !fact.sender.contains('\0'),
            "invalid sender"
        );
        if matches!(fact.auth_method, AuthMethod::GithubOidc) {
            ensure!(
                RepositoryIdentity::new(&fact.sender) == fact.repository,
                "sender does not own repository"
            );
        }
        Ok(fact)
    }
}
