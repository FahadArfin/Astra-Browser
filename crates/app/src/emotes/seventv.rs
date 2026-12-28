use std::fmt;

use serde::{
    de::{DeserializeOwned, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;

use super::MAX_CODE_BYTES;

pub(super) const API: &str = "https://7tv.io/v3/emote-sets/global";
const CHANNEL_API: &str = "https://7tv.io/v3/users/twitch/";
const SET_API: &str = "https://7tv.io/v3/emote-sets/";
const SET_PAGE: &str = "https://7tv.app/emote-sets/";
const MAX_RECORDS: usize = 10_000;
// A JSON escape can use six bytes per decoded byte, plus the enclosing quotes.
const MAX_ALIAS_TOKEN_BYTES: usize = MAX_CODE_BYTES * 6 + 2;

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let channel_id = input.parse::<std::num::NonZeroU64>().ok()?;
    Some(format!("{CHANNEL_API}{channel_id}"))
}

pub(super) fn set_endpoint(input: &str) -> Option<String> {
    let id = input
        .strip_prefix(SET_PAGE)
        .or_else(|| input.strip_prefix(SET_API))
        .map_or(input, |path| {
            let path = path.split_once(['?', '#']).map_or(path, |(path, _)| path);
            path.strip_suffix('/').unwrap_or(path)
        });
    let valid = match id.len() {
        24 => id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        26 => id.bytes().all(|byte| {
            matches!(
                byte.to_ascii_uppercase(),
                b'0'..=b'9' | b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'T' | b'V'..=b'Z'
            )
        }),
        _ => false,
    };
    valid.then(|| format!("{SET_API}{id}"))
}

pub(super) fn channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let channel: Channel = parse_catalog(response)?;
    Ok(channel.emote_set.unwrap_or_default().into_codes())
}

pub(super) fn codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let set: EmoteSet = parse_catalog(response)?;
    Ok(set.into_codes())
}

fn parse_catalog<T: DeserializeOwned>(response: &[u8]) -> serde_json::Result<T> {
    let json =
        std::str::from_utf8(response).map_err(<serde_json::Error as serde::de::Error>::custom)?;
    serde_json::from_str(json)
}

#[derive(Deserialize)]
struct Channel {
    emote_set: Option<EmoteSet>,
}

#[derive(Default, Deserialize)]
struct EmoteSet {
    emotes: Option<Aliases>,
}

impl EmoteSet {
    fn into_codes(self) -> Vec<String> {
        self.emotes.map_or_else(Vec::new, |aliases| aliases.0)
    }
}

struct Aliases(Vec<String>);

impl<'de> Deserialize<'de> for Aliases {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_seq(AliasList)
    }
}

struct AliasList;

impl<'de> Visitor<'de> for AliasList {
    type Value = Aliases;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a 7TV emote list")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
        let mut codes = Vec::new();
        for _ in 0..MAX_RECORDS {
            let Some(ActiveEmote(code)) = entries.next_element()? else {
                return Ok(Aliases(codes));
            };
            if let Some(code) = code {
                codes.push(code);
            }
        }
        while entries.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Aliases(codes))
    }
}

struct ActiveEmote(Option<String>);

impl<'de> Deserialize<'de> for ActiveEmote {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_any(ActiveEmoteVisitor)
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum EmoteField {
    Name,
    #[serde(other)]
    Other,
}

struct ActiveEmoteVisitor;

impl<'de> Visitor<'de> for ActiveEmoteVisitor {
    type Value = ActiveEmote;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an active 7TV emote")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
        // Decode only the active alias. Image and owner metadata stay in the
        // input and are skipped once by the same response deserializer.
        let mut name = None;
        let mut duplicate_name = false;
        while let Some(field) = fields.next_key()? {
            match field {
                EmoteField::Name if name.is_none() => name = Some(fields.next_value()?),
                EmoteField::Name => {
                    duplicate_name = true;
                    fields.next_value::<IgnoredAny>()?;
                }
                EmoteField::Other => {
                    fields.next_value::<IgnoredAny>()?;
                }
            }
        }
        let code = if duplicate_name {
            None
        } else {
            name.and_then(active_code)
        };
        Ok(ActiveEmote(code))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
        while items.next_element::<IgnoredAny>()?.is_some() {}
        Ok(ActiveEmote(None))
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(ActiveEmote(None))
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(ActiveEmote(None))
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(ActiveEmote(None))
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(ActiveEmote(None))
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(ActiveEmote(None))
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(ActiveEmote(None))
    }
}

fn active_code(name: &RawValue) -> Option<String> {
    let name = name.get();
    if name.len() > MAX_ALIAS_TOKEN_BYTES {
        return None;
    }
    let text = name.strip_prefix('"')?.strip_suffix('"')?;
    if !text.contains('\\') {
        return (!text.is_empty() && text.len() <= MAX_CODE_BYTES).then(|| text.to_owned());
    }
    let code: String = serde_json::from_str(name).ok()?;
    (!code.is_empty() && code.len() <= MAX_CODE_BYTES).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_public_set_endpoint_from_ids_only() {
        assert_eq!(
            set_endpoint("60a115d3ae3bdf669d182b30").as_deref(),
            Some("https://7tv.io/v3/emote-sets/60a115d3ae3bdf669d182b30")
        );
        assert_eq!(
            set_endpoint("01ARZ3NDEKTSV4RRFFQ69G5FAV").as_deref(),
            Some("https://7tv.io/v3/emote-sets/01ARZ3NDEKTSV4RRFFQ69G5FAV")
        );
        assert!(set_endpoint("60a115d3ae3bdf669d18/230").is_none());
        assert!(set_endpoint("01ARZ3NDEKTSV4RRFFQ69G5FA?").is_none());
    }

    #[test]
    fn uses_the_active_alias_even_when_two_entries_share_an_id() {
        let set = json!({
            "emotes": [
                {"id": "one", "name": "FirstAlias", "data": {"name": "Canonical"}},
                {"id": "one", "name": "(SecondAlias)", "data": null},
                {"id": "two", "name": "firstalias"}
            ]
        });

        assert_eq!(
            codes(&serde_json::to_vec(&set).unwrap()).unwrap(),
            ["FirstAlias", "(SecondAlias)", "firstalias"]
        );
    }

    #[test]
    fn ignores_invalid_entries_and_never_falls_back_to_canonical_names() {
        let set = json!({
            "emotes": [
                {"data": {"name": "CanonicalOnly"}},
                {"name": 123},
                "BareString",
                null,
                {"name": "ValidAlias"}
            ]
        });

        assert_eq!(
            codes(&serde_json::to_vec(&set).unwrap()).unwrap(),
            ["ValidAlias"]
        );
        assert!(codes(br#"{"emotes":{"name":"NotASet"}}"#).is_err());
        assert!(codes(br#"{"status":"Service unavailable"}"#)
            .unwrap()
            .is_empty());
    }
}
