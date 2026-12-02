use anyhow::{Result, anyhow};
use jsonschema::Validator;
use serde_json::Value;
use std::sync::LazyLock;

pub(crate) type Contract = LazyLock<Result<Validator>>;

pub(crate) fn parse_schema(text: &str) -> Result<Value> {
    Ok(serde_json::from_str(text)?)
}

pub(crate) fn validator(schema: &Value) -> Result<Validator> {
    jsonschema::validator_for(schema).map_err(|error| anyhow!("invalid bundled schema: {error}"))
}

pub(crate) fn is_valid(contract: &Contract, document: &Value) -> Result<bool> {
    contract
        .as_ref()
        .map(|validator| validator.is_valid(document))
        .map_err(|error| anyhow!("{error:#}"))
}
