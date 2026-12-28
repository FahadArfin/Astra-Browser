use std::fmt;

use serde::{
    de::{DeserializeSeed, Error, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;
use url::Url;

// Cached global endpoint used by the BetterTTV extension.
pub(super) const API: &str = "https://api.betterttv.net/3/cached/emotes/global";
const CHANNEL_API: &str = "https://api.betterttv.net/3/cached/users/twitch/";
const YOUTUBE_CHANNEL_API: &str = "https://api.betterttv.net/3/cached/users/youtube/";
const MAX_RECORDS: usize = 10_000;
const MAX_ENCODED_CODE_BYTES: usize = super::MAX_CODE_BYTES * 6 + 2;

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    let id = input.strip_prefix(CHANNEL_API).unwrap_or(input);
    if !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let channel_id = id.parse::<std::num::NonZeroU64>().ok()?;
    Some(format!("{CHANNEL_API}{channel_id}"))
}

pub(super) fn youtube_channel_endpoint(input: &str) -> Option<String> {
    if valid_youtube_id(input) {
        return Some(format!("{YOUTUBE_CHANNEL_API}{input}"));
    }
    let url = Url::parse(input).ok()?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("youtube.com" | "www.youtube.com" | "m.youtube.com")
        )
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().strip_prefix("/channel/")?;
    let id = path.strip_suffix('/').unwrap_or(path);
    valid_youtube_id(id).then(|| format!("{YOUTUBE_CHANNEL_API}{id}"))
}

fn valid_youtube_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let mut codes = Vec::new();
    read_list(response, &mut codes, MAX_RECORDS, Motion::Any)?;
    Ok(codes)
}

pub(super) fn channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    read_channel(response, Scope::Both, Motion::Any)
}

pub(super) fn owned_channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    read_channel(response, Scope::Owned, Motion::Any)
}

pub(super) fn shared_channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    read_channel(response, Scope::Shared, Motion::Any)
}

pub(super) fn still_channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    read_channel(response, Scope::Both, Motion::Still)
}

enum Scope {
    Both,
    Owned,
    Shared,
}

#[derive(Clone, Copy)]
enum Motion {
    Any,
    Still,
}

fn read_channel(response: &[u8], scope: Scope, motion: Motion) -> serde_json::Result<Vec<String>> {
    let mut json = serde_json::Deserializer::from_slice(response);
    let codes = json.deserialize_map(ChannelList { scope, motion })?;
    json.end()?;
    Ok(codes)
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "camelCase")]
enum ChannelField {
    ChannelEmotes,
    SharedEmotes,
    #[serde(other)]
    Other,
}

struct ChannelList {
    scope: Scope,
    motion: Motion,
}

impl<'de> Visitor<'de> for ChannelList {
    type Value = Vec<String>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV channel response")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<String>, A::Error> {
        let mut codes = Vec::new();
        let mut remaining = MAX_RECORDS;
        let mut seen_owned = false;
        let mut seen_shared = false;
        let mut deferred_shared: Option<&RawValue> = None;

        while let Some(field) = map.next_key()? {
            let read_now = match field {
                ChannelField::ChannelEmotes => {
                    if std::mem::replace(&mut seen_owned, true) {
                        return Err(A::Error::duplicate_field("channelEmotes"));
                    }
                    matches!(self.scope, Scope::Owned | Scope::Both)
                }
                ChannelField::SharedEmotes => {
                    if std::mem::replace(&mut seen_shared, true) {
                        return Err(A::Error::duplicate_field("sharedEmotes"));
                    }
                    if matches!(self.scope, Scope::Both) && !seen_owned {
                        // The combined scope budgets records in owned-first order.
                        deferred_shared = map.next_value()?;
                        continue;
                    }
                    matches!(self.scope, Scope::Shared | Scope::Both)
                }
                ChannelField::Other => false,
            };
            if read_now && remaining > 0 {
                remaining = map.next_value_seed(CodeList {
                    codes: &mut codes,
                    remaining,
                    motion: self.motion,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }

        if let Some(list) =
            deferred_shared.filter(|list| remaining > 0 && list.get().starts_with('['))
        {
            read_list(list.get().as_bytes(), &mut codes, remaining, self.motion)
                .map_err(A::Error::custom)?;
        }
        Ok(codes)
    }
}

fn read_list(
    response: &[u8],
    codes: &mut Vec<String>,
    remaining: usize,
    motion: Motion,
) -> serde_json::Result<usize> {
    let mut json = serde_json::Deserializer::from_slice(response);
    let remaining = json.deserialize_seq(CodeList {
        codes,
        remaining,
        motion,
    })?;
    json.end()?;
    Ok(remaining)
}

struct CodeList<'a> {
    codes: &'a mut Vec<String>,
    remaining: usize,
    motion: Motion,
}

impl<'de> DeserializeSeed<'de> for CodeList<'_> {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<usize, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for CodeList<'_> {
    type Value = usize;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV emote array")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<usize, A::Error> {
        while self.remaining > 0 {
            let Some(code) = seq.next_element_seed(EmoteVisitor(self.motion))? else {
                return Ok(self.remaining);
            };
            self.remaining -= 1;
            if let Some(code) = code {
                self.codes.push(code);
            }
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(0)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<usize, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(self.remaining)
    }

    fn visit_bool<E>(self, _: bool) -> Result<usize, E> {
        Ok(self.remaining)
    }

    fn visit_i64<E>(self, _: i64) -> Result<usize, E> {
        Ok(self.remaining)
    }

    fn visit_u64<E>(self, _: u64) -> Result<usize, E> {
        Ok(self.remaining)
    }

    fn visit_f64<E>(self, _: f64) -> Result<usize, E> {
        Ok(self.remaining)
    }

    fn visit_str<E>(self, _: &str) -> Result<usize, E> {
        Ok(self.remaining)
    }

    fn visit_unit<E>(self) -> Result<usize, E> {
        Ok(self.remaining)
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum EmoteField {
    Code,
    Animated,
    #[serde(other)]
    Other,
}

struct EmoteVisitor(Motion);

impl<'de> DeserializeSeed<'de> for EmoteVisitor {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Option<String>, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for EmoteVisitor {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV emote record")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<String>, A::Error> {
        let mut code: Option<&RawValue> = None;
        let mut still = false;
        while let Some(field) = map.next_key()? {
            match field {
                EmoteField::Code => code = map.next_value()?,
                EmoteField::Animated if matches!(self.0, Motion::Still) => {
                    still = map.next_value::<&RawValue>()?.get() == "false";
                }
                EmoteField::Animated | EmoteField::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if matches!(self.0, Motion::Still) && !still {
            return Ok(None);
        }
        Ok(code.and_then(read_code))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Option<String>, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Option<String>, E> {
        Ok(None)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Option<String>, E> {
        Ok(None)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Option<String>, E> {
        Ok(None)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Option<String>, E> {
        Ok(None)
    }

    fn visit_str<E>(self, _: &str) -> Result<Option<String>, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Option<String>, E> {
        Ok(None)
    }
}

fn read_code(raw: &RawValue) -> Option<String> {
    let encoded = raw.get();
    // A JSON string can expand each byte into at most six encoded bytes.
    if encoded.len() > MAX_ENCODED_CODE_BYTES {
        return None;
    }
    let text = encoded.strip_prefix('"')?.strip_suffix('"')?;
    if !text.contains('\\') {
        return (!text.is_empty() && text.len() <= super::MAX_CODE_BYTES).then(|| text.to_owned());
    }
    let code: String = serde_json::from_str(encoded).ok()?;
    (!code.is_empty() && code.len() <= super::MAX_CODE_BYTES).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twitch_lookup_accepts_ids_and_exact_cached_links() {
        let expected = "https://api.betterttv.net/3/cached/users/twitch/42";
        for input in ["00042", expected] {
            assert_eq!(channel_endpoint(input).as_deref(), Some(expected));
        }
        for input in [
            "0",
            "https://api.betterttv.net/3/cached/users/twitch/42?login=ignored",
            "https://api.betterttv.net.example/3/cached/users/twitch/42",
            "https://api.betterttv.net/3/cached/users/youtube/42",
        ] {
            assert!(channel_endpoint(input).is_none());
        }
    }

    #[test]
    fn still_channel_lookup_uses_explicit_animation_metadata() {
        let response = br#"{
            "sharedEmotes":[{"code":"StillShared","animated":false}],
            "channelEmotes":[
                {"code":"Animated","animated":true},
                {"code":"Unknown"},
                {"code":"Invalid","animated":"false"},
                {"animated":false,"code":"StillOwned"}
            ]
        }"#;

        assert_eq!(
            still_channel_codes(response).unwrap(),
            ["StillOwned", "StillShared"]
        );
        assert_eq!(
            channel_codes(response).unwrap(),
            [
                "Animated",
                "Unknown",
                "Invalid",
                "StillOwned",
                "StillShared"
            ]
        );
    }

    #[test]
    fn selects_channel_scope_in_either_field_order() {
        let owned_first =
            br#"{"channelEmotes":[{"code":"Owned"}],"sharedEmotes":[{"code":"Shared"}]}"#;
        let shared_first =
            br#"{"sharedEmotes":[{"code":"Shared"}],"channelEmotes":[{"code":"Owned"}]}"#;

        for response in [owned_first, shared_first] {
            assert_eq!(channel_codes(response).unwrap(), ["Owned", "Shared"]);
            assert_eq!(owned_channel_codes(response).unwrap(), ["Owned"]);
            assert_eq!(shared_channel_codes(response).unwrap(), ["Shared"]);
        }
    }

    #[test]
    fn deferred_shared_list_obeys_remaining_record_budget() {
        let response = format!(
            r#"{{"sharedEmotes":[{{"code":"Shared"}}],"channelEmotes":[{}null]}}"#,
            "null,".repeat(MAX_RECORDS - 1)
        );

        assert!(channel_codes(response.as_bytes()).unwrap().is_empty());
        assert_eq!(
            shared_channel_codes(response.as_bytes()).unwrap(),
            ["Shared"]
        );
    }
}
