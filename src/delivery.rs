//! What the gateway states about a delivery: when it received it and its identity (why:DEC-0078).

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Deserializer, de::Error};
use uuid::{NoContext, Timestamp, Uuid};

const MAX_AGE: TimeDelta = TimeDelta::hours(24);
const MAX_CLOCK_DIFFERENCE: TimeDelta = TimeDelta::minutes(5);
const UTC_WITH_MICROSECONDS: usize = "2026-12-25T10:00:00.000000Z".len();

/// The outcome of storing a delivery that may have been stored before.
pub enum Stored<T> {
    New(T),
    Repeated(T),
}

/// The attestation ID for a receipt time, so that identifiers follow the time of receipt also
/// when a delivery arrives late.
pub(crate) fn attestation_id(received_at: Option<DateTime<Utc>>) -> Uuid {
    let received = received_at.and_then(|time| {
        let seconds = u64::try_from(time.timestamp()).ok()?;
        Some(Timestamp::from_unix(
            NoContext,
            seconds,
            time.timestamp_subsec_nanos(),
        ))
    });
    received.map_or_else(Uuid::now_v7, Uuid::new_v7)
}

pub(crate) fn deserialize_received_at<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DateTime<Utc>>, D::Error> {
    let text = String::deserialize(deserializer)?;
    parse_received_at(&text, Utc::now())
        .map(Some)
        .ok_or_else(|| D::Error::custom("invalid receipt time"))
}

fn parse_received_at(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let utc = text.ends_with('Z') && text.as_bytes().get(10) == Some(&b'T');
    if !utc || text.len() > UTC_WITH_MICROSECONDS || text.get(17..19) == Some("60") {
        return None;
    }
    let time = DateTime::parse_from_rfc3339(text).ok()?.to_utc();
    (now - MAX_AGE..=now + MAX_CLOCK_DIFFERENCE)
        .contains(&time)
        .then_some(time)
}

pub(crate) fn deserialize_delivery_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Uuid>, D::Error> {
    crate::attestation::RunId::deserialize(deserializer).map(|id| Some(id.0))
}

#[cfg(test)]
mod tests {
    use super::parse_received_at;
    use chrono::{DateTime, Utc};

    // @verifies REQ-0183: the receipt time is UTC with a literal Z, at most 24 hours old and at
    // most 5 minutes ahead.
    #[test]
    fn a_receipt_time_is_recent_and_in_utc() {
        let now: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().expect("a time");
        for (text, valid) in [
            ("2026-12-25T10:00:00Z", true),
            ("2026-12-25T09:59:59.123456Z", true),
            ("2026-12-24T10:00:00Z", true),
            ("2026-12-24T09:59:59.999999Z", false),
            ("2026-12-25T10:05:00Z", true),
            ("2026-12-25T10:05:00.000001Z", false),
            ("2026-12-25T09:59:59.1234567Z", false),
            ("2026-12-25T09:59:59+00:00", false),
            ("2026-12-25T09:59:59z", false),
            ("2026-12-25 09:59:59Z", false),
            ("2026-12-25T09:59:60Z", false),
            ("2026-12-25", false),
            ("", false),
        ] {
            assert_eq!(parse_received_at(text, now).is_some(), valid, "{text}");
        }
    }
}
