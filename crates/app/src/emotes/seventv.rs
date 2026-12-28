use std::fmt;

use serde::{
    de::{IgnoredAny, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;

use super::MAX_CODE_BYTES;

pub(super) const API: &str = "https://7tv.io/v3/emote-sets/global";
const CHANNEL_API: &str = "https://7tv.io/v3/users/twitch/";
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

pub(super) fn channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let channel: Channel = serde_json::from_slice(response)?;
    Ok(channel.emote_set.unwrap_or_default().into_codes())
}

pub(super) fn codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let set: EmoteSet = serde_json::from_slice(response)?;
    Ok(set.into_codes())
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
            let Some(entry) = entries.next_element::<&RawValue>()? else {
                return Ok(Aliases(codes));
            };
            if let Some(code) = active_code(entry) {
                codes.push(code);
            }
        }
        while entries.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Aliases(codes))
    }
}

#[derive(Deserialize)]
struct ActiveEmote<'a> {
    #[serde(borrow)]
    name: Option<&'a RawValue>,
}

fn active_code(entry: &RawValue) -> Option<String> {
    let raw = entry.get();
    if !raw.starts_with('{') {
        return None;
    }
    // The active name is the alias that viewers type. Skip canonical names,
    // image variants and all other metadata without allocating a JSON tree.
    let emote: ActiveEmote<'_> = serde_json::from_str(raw).ok()?;
    let name = emote.name?.get();
    if name.len() > MAX_ALIAS_TOKEN_BYTES {
        return None;
    }
    let code: String = serde_json::from_str(name).ok()?;
    (!code.is_empty() && code.len() <= MAX_CODE_BYTES).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
