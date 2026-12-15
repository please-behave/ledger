use crate::attestation::AuthMethod;
use crate::contract::{Contract, is_valid, parse_schema, validator};
use crate::registration::RegistrationJson;
use crate::repository_identity::RepositoryIdentity;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

static VALIDATOR: Contract = LazyLock::new(|| {
    validator(&parse_schema(include_str!(
        "../why/contracts/ingest/deployment-fact.schema.json"
    ))?)
});

#[derive(Deserialize)]
pub(crate) struct DeploymentFact {
    pub target: String,
    pub repository: RepositoryIdentity,
    pub version: Option<String>,
    pub commit: Option<String>,
    pub sender: String,
    pub auth_method: AuthMethod,
}

impl DeploymentFact {
    pub fn parse(body: &[u8]) -> Result<Self> {
        let RegistrationJson(document) = serde_json::from_slice(body)?;
        ensure!(is_valid(&VALIDATOR, &document)?, "invalid deployment fact");
        Ok(serde_json::from_value(document)?)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeploymentOutcome {
    Created,
    Unchanged,
}
