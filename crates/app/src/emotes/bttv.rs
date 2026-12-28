use std::fmt;

use serde::{
    de::{IgnoredAny, SeqAccess, Visitor},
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
            let Some(record) = seq.next_element::<&RawValue>()? else {
                return Ok(self.remaining);
            };
            self.remaining -= 1;
            if let Some(code) = read_code(record) {
                self.codes.push(code);
            }
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(0)
    }
}

#[derive(Deserialize)]
struct Emote<'a> {
    #[serde(borrow)]
    code: Option<&'a RawValue>,
}

fn read_code(record: &RawValue) -> Option<String> {
    if !record.get().starts_with('{') {
        return None;
    }
    let Emote { code } = serde_json::from_str(record.get()).ok()?;
    let encoded = code?.get();
    // A JSON string can expand each byte into at most six encoded bytes.
    if !encoded.starts_with('"') || encoded.len() > MAX_ENCODED_CODE_BYTES {
        return None;
    }
    let code: String = serde_json::from_str(encoded).ok()?;
    (!code.is_empty() && code.len() <= super::MAX_CODE_BYTES).then_some(code)
}
