use serde::{Deserialize, Deserializer, Serialize, de::Error};
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, Postgres};
use sqlx::{Encode, Type};
use std::fmt;
use std::ops::Deref;

/// A repository identity `host/owner/name`, or a host, owner, repository name or scope where they
/// enter apart. It can only be constructed in lowercase, the one form the ledger stores and
/// compares (DEC-0011).
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct RepositoryIdentity(String);

impl RepositoryIdentity {
    pub(crate) fn deserialize_ingest<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        const MAX_REPOSITORY_CHARS: usize = 2_048;
        let value = String::deserialize(deserializer)?;
        if value.is_empty()
            || value.contains('\0')
            || value.chars().nth(MAX_REPOSITORY_CHARS).is_some()
        {
            return Err(D::Error::custom("invalid repository"));
        }
        let identity = Self::new(&value);
        if identity.chars().nth(MAX_REPOSITORY_CHARS).is_some() {
            return Err(D::Error::custom("normalized repository is too long"));
        }
        Ok(identity)
    }

    #[must_use]
    pub fn new(identity: &str) -> Self {
        Self(identity.to_lowercase())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for RepositoryIdentity {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RepositoryIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RepositoryIdentity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|identity| Self::new(&identity))
    }
}

impl Type<Postgres> for RepositoryIdentity {
    fn type_info() -> PgTypeInfo {
        <String as Type<Postgres>>::type_info()
    }

    fn compatible(type_info: &PgTypeInfo) -> bool {
        <String as Type<Postgres>>::compatible(type_info)
    }
}

impl PgHasArrayType for RepositoryIdentity {
    fn array_type_info() -> PgTypeInfo {
        <String as PgHasArrayType>::array_type_info()
    }
}

impl Encode<'_, Postgres> for RepositoryIdentity {
    fn encode_by_ref(&self, buffer: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <&str as Encode<Postgres>>::encode(self.as_str(), buffer)
    }
}
