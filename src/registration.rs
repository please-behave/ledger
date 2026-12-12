use crate::attestation::{valid_rule_identity, valid_version};
use crate::contract::{Contract, is_valid, parse_schema, validator};
use crate::rule_digest::{RuleDigestInput, RuleDigestV2Input, RuleKind, rule_digest_v2};
use anyhow::{Context, Result, bail, ensure};
use serde::de::value::MapAccessDeserializer;
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use std::fmt;
use std::marker::PhantomData;
use std::sync::LazyLock;

static VALIDATOR: Contract = LazyLock::new(|| {
    validator(&parse_schema(include_str!(
        "../why/contracts/ingest/rule-registration.schema.json"
    ))?)
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegistrationRequest {
    pub sender: String,
    pub commit: String,
    pub rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub source: String,
    pub path: String,
    pub id: String,
    pub version: String,
    pub kind: Kind,
    pub name: Option<String>,
    pub description: Option<String>,
    pub blocking: Option<bool>,
    pub prompt: Option<String>,
    pub knowledge: Option<Box<RawValue>>,
    pub definition: Map<String, Value>,
    pub files: Map<String, Value>,
    #[serde(default)]
    pub shared_files: Map<String, Value>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Check,
    Review,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Review => "review",
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Outcome {
    pub outcome: OutcomeKind,
    pub digest: String,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OutcomeKind {
    Created,
    Unchanged,
    Conflict,
}

// Serde's derived struct visitors also accept positional arrays.
pub(crate) struct JsonObject<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = JsonObject<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(JsonObject)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

impl RegistrationRequest {
    pub fn parse(body: &[u8]) -> Result<(Self, Vec<String>)> {
        let UniqueJson(document) = serde_json::from_slice::<UniqueJson<true>>(body)?;
        ensure!(
            is_valid(&VALIDATOR, &document)?,
            "invalid rule registration"
        );
        let request: Self = serde_json::from_slice(body)?;
        let digests = request
            .rules
            .iter()
            .map(|rule| rule.digest(&rule.version))
            .collect::<Result<_>>()?;
        Ok((request, digests))
    }
}

impl Rule {
    pub(crate) fn digest(&self, version: &str) -> Result<String> {
        ensure!(
            valid_rule_identity(&self.source, &self.path, &self.id) && valid_version(&self.version),
            "invalid rule identity or version"
        );
        let kind = match (self.kind, self.blocking, self.prompt.as_deref()) {
            (Kind::Check, None, None) => RuleKind::Check,
            (Kind::Review, Some(blocking), Some(prompt)) => RuleKind::Review { blocking, prompt },
            _ => bail!("invalid fields for rule kind"),
        };
        let knowledge = self
            .knowledge
            .as_deref()
            .map(|raw| serde_json::from_str::<RegistrationJson>(raw.get()))
            .transpose()?;
        let knowledge = knowledge
            .as_ref()
            .map(|value| value.0.as_object().context("knowledge must be an object"))
            .transpose()?;
        rule_digest_v2(&RuleDigestV2Input {
            metadata: RuleDigestInput {
                source: &self.source,
                path: &self.path,
                id: &self.id,
                version,
                kind,
                name: self.name.as_deref(),
                description: self.description.as_deref(),
                knowledge,
            },
            definition: &self.definition,
            files: &self.files,
            shared_files: &self.shared_files,
        })
    }
}

pub(crate) fn parse_unique_integer_json(body: &[u8]) -> Result<Value> {
    serde_json::from_slice::<UniqueJson<true>>(body)
        .map(|UniqueJson(value)| value)
        .map_err(Into::into)
}

// Parse objects before insertion into a JSON map would discard duplicate keys.
pub(crate) struct RegistrationJson(pub Value);

impl<'de> Deserialize<'de> for RegistrationJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UniqueJson::<false>::deserialize(deserializer).map(|value| Self(value.0))
    }
}

struct UniqueJson<const INTEGERS: bool>(Value);

impl<'de, const INTEGERS: bool> Deserialize<'de> for UniqueJson<INTEGERS> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(RegistrationJsonVisitor::<INTEGERS>)
    }
}

struct RegistrationJsonVisitor<const INTEGERS: bool>;

impl<'de, const INTEGERS: bool> Visitor<'de> for RegistrationJsonVisitor<INTEGERS> {
    type Value = UniqueJson<INTEGERS>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if INTEGERS {
            formatter.write_str("a string, boolean, signed 64-bit integer, array or object")
        } else {
            formatter.write_str("a string, boolean, array or object")
        }
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::String(value.to_owned())))
    }

    fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(UniqueJson(Value::Bool(value)))
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
        if INTEGERS {
            Ok(UniqueJson(Value::Number(value.into())))
        } else {
            Err(E::invalid_type(serde::de::Unexpected::Signed(value), &self))
        }
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
        let integer = i64::try_from(value)
            .map_err(|_| E::invalid_value(serde::de::Unexpected::Unsigned(value), &self))?;
        self.visit_i64(integer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Self::Value, A::Error> {
        let mut items = Vec::new();
        while let Some(UniqueJson::<INTEGERS>(value)) = sequence.next_element()? {
            items.push(value);
        }
        Ok(UniqueJson(Value::Array(items)))
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut members = Map::new();
        while let Some((key, UniqueJson::<INTEGERS>(value))) = map.next_entry()? {
            if members.insert(key, value).is_some() {
                return Err(serde::de::Error::custom("duplicate JSON member"));
            }
        }
        Ok(UniqueJson(Value::Object(members)))
    }
}
