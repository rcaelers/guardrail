use object_store::ObjectMeta;
use serde::{Deserialize, Deserializer, de::Error};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub fn parse_expiry(value: &str) -> Result<OffsetDateTime, time::error::Parse> {
    let value = value.trim();
    // The old expiry parser also accepted a numeric offset without a colon.
    if let Some((date, offset)) = value.split_at_checked(value.len().saturating_sub(5))
        && let [
            b'+' | b'-',
            b'0'..=b'9',
            b'0'..=b'9',
            b'0'..=b'9',
            b'0'..=b'9',
        ] = offset.as_bytes()
    {
        return OffsetDateTime::parse(
            &format!("{date}{}:{}", &offset[..3], &offset[3..]),
            &Rfc3339,
        );
    }
    OffsetDateTime::parse(value, &Rfc3339)
}

pub fn deserialize_expiry<'de, D>(deserializer: D) -> Result<Option<OffsetDateTime>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)?
        .map(|value| parse_expiry(&value).map_err(D::Error::custom))
        .transpose()
}

pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .expect("the current UTC time is representable as RFC 3339")
}

pub fn object_modified_at_nanos(meta: &ObjectMeta) -> i128 {
    let modified = meta.last_modified;
    i128::from(modified.timestamp()) * 1_000_000_000 + i128::from(modified.timestamp_subsec_nanos())
}
