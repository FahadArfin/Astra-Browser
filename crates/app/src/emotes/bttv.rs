use std::collections::HashSet;

use serde_json::Value;

// Cached global endpoint used by the BetterTTV extension.
pub(super) const API: &str = "https://api.betterttv.net/3/cached/emotes/global";
const CHANNEL_API: &str = "https://api.betterttv.net/3/cached/users/twitch/";
const MAX_RECORDS: usize = 10_000;

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let channel_id = input.parse::<std::num::NonZeroU64>().ok()?;
    Some(format!("{CHANNEL_API}{channel_id}"))
}

pub(super) fn codes(json: &Value) -> Vec<String> {
    collect_codes(json.as_array().into_iter().flatten())
}

pub(super) fn channel_codes(json: &Value) -> Vec<String> {
    collect_codes(channel_emotes(json).chain(shared_emotes(json)))
}

pub(super) fn owned_channel_codes(json: &Value) -> Vec<String> {
    collect_codes(channel_emotes(json))
}

pub(super) fn shared_channel_codes(json: &Value) -> Vec<String> {
    collect_codes(shared_emotes(json))
}

fn channel_emotes(json: &Value) -> impl Iterator<Item = &Value> {
    json.get("channelEmotes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn shared_emotes(json: &Value) -> impl Iterator<Item = &Value> {
    json.get("sharedEmotes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn collect_codes<'a>(emotes: impl Iterator<Item = &'a Value>) -> Vec<String> {
    let mut seen = HashSet::new();
    emotes
        .take(MAX_RECORDS)
        .filter_map(|emote| emote.get("code")?.as_str())
        .filter(|code| {
            !code.is_empty() && code.len() <= super::MAX_CODE_BYTES && seen.insert(*code)
        })
        .map(str::to_owned)
        .collect()
}
