use std::fmt;

use serde::{
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;

// Cached global endpoint used by the BetterTTV extension.
pub(super) const API: &str = "https://api.betterttv.net/3/cached/emotes/global";
const CHANNEL_API: &str = "https://api.betterttv.net/3/cached/users/twitch/";
const MAX_RECORDS: usize = 10_000;
const MAX_ENCODED_CODE_BYTES: usize = super::MAX_CODE_BYTES * 6 + 2;

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let channel_id = input.parse::<std::num::NonZeroU64>().ok()?;
    Some(format!("{CHANNEL_API}{channel_id}"))
}

pub(super) fn codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let mut codes = Vec::new();
    read_list(response, &mut codes, MAX_RECORDS)?;
    Ok(codes)
}

pub(super) fn channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    read_channel(response, Scope::Both)
}

pub(super) fn owned_channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    read_channel(response, Scope::Owned)
}

pub(super) fn shared_channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    read_channel(response, Scope::Shared)
}

#[derive(Deserialize)]
struct Channel<'a> {
    #[serde(borrow, rename = "channelEmotes")]
    owned: Option<&'a RawValue>,
    #[serde(borrow, rename = "sharedEmotes")]
    shared: Option<&'a RawValue>,
}

enum Scope {
    Both,
    Owned,
    Shared,
}

fn read_channel(response: &[u8], scope: Scope) -> serde_json::Result<Vec<String>> {
    let Channel { owned, shared } = serde_json::from_slice(response)?;
    // Borrow both lists to apply the combined record limit in owned-first order,
    // even when the provider sends the shared list first.
    let lists = match scope {
        Scope::Both => [owned, shared],
        Scope::Owned => [owned, None],
        Scope::Shared => [shared, None],
    };
    let mut codes = Vec::new();
    let mut remaining = MAX_RECORDS;
    for list in lists.into_iter().flatten() {
        if remaining == 0 {
            break;
        }
        if list.get().starts_with('[') {
            remaining = read_list(list.get().as_bytes(), &mut codes, remaining)?;
        }
    }
    Ok(codes)
}

fn read_list(
    response: &[u8],
    codes: &mut Vec<String>,
    remaining: usize,
) -> serde_json::Result<usize> {
    let mut json = serde_json::Deserializer::from_slice(response);
    let remaining = json.deserialize_seq(CodeList { codes, remaining })?;
    json.end()?;
    Ok(remaining)
}

struct CodeList<'a> {
    codes: &'a mut Vec<String>,
    remaining: usize,
}

impl<'de> Visitor<'de> for CodeList<'_> {
    type Value = usize;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV emote array")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<usize, A::Error> {
        while self.remaining > 0 {
            let Some(Emote(code)) = seq.next_element()? else {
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
}

struct Emote(Option<String>);

impl<'de> Deserialize<'de> for Emote {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(EmoteVisitor)
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum EmoteField {
    Code,
    #[serde(other)]
    Other,
}

struct EmoteVisitor;

impl<'de> Visitor<'de> for EmoteVisitor {
    type Value = Emote;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV emote record")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Emote, A::Error> {
        let mut code: Option<&RawValue> = None;
        while let Some(field) = map.next_key()? {
            match field {
                EmoteField::Code => code = map.next_value()?,
                EmoteField::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Emote(code.and_then(read_code)))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Emote, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Emote(None))
    }

    fn visit_bool<E>(self, _: bool) -> Result<Emote, E> {
        Ok(Emote(None))
    }

    fn visit_i64<E>(self, _: i64) -> Result<Emote, E> {
        Ok(Emote(None))
    }

    fn visit_u64<E>(self, _: u64) -> Result<Emote, E> {
        Ok(Emote(None))
    }

    fn visit_f64<E>(self, _: f64) -> Result<Emote, E> {
        Ok(Emote(None))
    }

    fn visit_str<E>(self, _: &str) -> Result<Emote, E> {
        Ok(Emote(None))
    }

    fn visit_unit<E>(self) -> Result<Emote, E> {
        Ok(Emote(None))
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
