use std::{collections::HashSet, num::NonZeroU64};

use serde_json::Value;

pub(super) const API: &str = "https://api.frankerfacez.com/v1/set/global";
const ROOM_API: &str = "https://api.frankerfacez.com/v1/room/";
const ROOM_ID_API: &str = "https://api.frankerfacez.com/v1/room/id/";

const MAX_DEFAULT_SETS: usize = 64;
const MAX_EMOTE_RECORDS: usize = 10_000;
const MAX_CODE_BYTES: usize = 128;
const HIDDEN_MODIFIER: u64 = 1;

pub(super) fn channel_endpoint(login: &str) -> Option<String> {
    if login.is_empty()
        || login.len() > 25
        || !login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let mut endpoint = format!("{ROOM_API}{login}");
    endpoint[ROOM_API.len()..].make_ascii_lowercase();
    Some(endpoint)
}

pub(super) fn channel_id_endpoint(input: &str) -> Option<String> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let id = input.parse::<NonZeroU64>().ok()?;
    Some(format!("{ROOM_ID_API}{id}"))
}

pub(super) fn channel_codes(json: &Value) -> Vec<String> {
    // Login and Twitch ID lookups return the same room and sets envelope.
    let room_set = json
        .get("room")
        .and_then(|room| room.get("set"))
        .and_then(set_id);
    collect_codes(json, room_set)
}

pub(super) fn codes(json: &Value) -> Vec<String> {
    // The response can include additional sets reserved for individual users.
    let default_sets = json.get("default_sets").and_then(Value::as_array);
    let mut seen_sets = HashSet::new();
    let set_ids = default_sets
        .into_iter()
        .flatten()
        .take(MAX_DEFAULT_SETS)
        .filter_map(set_id)
        .filter(|id| seen_sets.insert(*id));
    collect_codes(json, set_ids)
}

fn set_id(id: &Value) -> Option<u64> {
    id.as_u64().or_else(|| id.as_str()?.parse().ok())
}

fn collect_codes(json: &Value, ids: impl IntoIterator<Item = u64>) -> Vec<String> {
    let Some(sets) = json.get("sets").and_then(Value::as_object) else {
        return Vec::new();
    };
    ids.into_iter()
        .filter_map(|id| sets.get(&id.to_string()))
        .filter_map(|set| set.get("emoticons")?.as_array())
        .flatten()
        .take(MAX_EMOTE_RECORDS)
        .filter_map(public_code)
        .map(str::to_owned)
        .collect()
}

fn public_code(emote: &Value) -> Option<&str> {
    if emote.get("public")?.as_bool() != Some(true) || emote.get("hidden")?.as_bool() != Some(false)
    {
        return None;
    }
    let modifier_flags = match emote.get("modifier_flags") {
        None | Some(Value::Null) => 0,
        Some(flags) => flags.as_u64()?,
    };
    if modifier_flags & HIDDEN_MODIFIER != 0 {
        return None;
    }
    let code = emote.get("name")?.as_str()?;
    (!code.is_empty() && code.len() <= MAX_CODE_BYTES).then_some(code)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn extracts_the_declared_room_set_for_both_lookup_routes() {
        let mut response = json!({
            "room": {"id": "example_stream", "twitch_id": 420, "set": 9},
            "sets": {
                "3": {"id": 3, "emoticons": [
                    {"name": "OtherRoom", "public": true, "hidden": false}
                ]},
                "9": {"id": 9, "emoticons": [
                    {"name": "RoomCode", "public": true, "hidden": false},
                    {"name": "Private", "public": false, "hidden": false}
                ]}
            }
        });
        assert_eq!(channel_codes(&response), ["RoomCode"]);
        response["room"]["set"] = json!("9");
        assert_eq!(channel_codes(&response), ["RoomCode"]);
        response["room"]["set"] = Value::Null;
        assert!(channel_codes(&response).is_empty());
    }

    #[test]
    fn forms_distinct_login_and_id_endpoints() {
        assert_eq!(
            channel_endpoint("Example_Stream").as_deref(),
            Some("https://api.frankerfacez.com/v1/room/example_stream")
        );
        assert_eq!(
            channel_id_endpoint("00420").as_deref(),
            Some("https://api.frankerfacez.com/v1/room/id/420")
        );
        assert!(channel_endpoint("foo/bar").is_none());
        assert!(channel_id_endpoint("+420").is_none());
        assert!(channel_id_endpoint("0").is_none());
    }

    #[test]
    fn reads_public_visible_codes_in_default_set_order() {
        let response = json!({
            "default_sets": [9, "3", "9", 7],
            "sets": {
                "3": {"emoticons": [
                    {"name": "Second", "public": true, "hidden": false, "modifier_flags": 2},
                    {"name": "Hidden", "public": true, "hidden": true},
                    {"name": "HiddenEffect", "public": true, "hidden": false, "modifier_flags": 3},
                    {"name": "Private", "public": false, "hidden": false}
                ]},
                "5": {"emoticons": [{"name": "UserOnly", "public": true, "hidden": false}]},
                "9": {"emoticons": [{"name": "First", "public": true, "hidden": false}]}
            }
        });

        assert_eq!(
            codes(&response),
            vec!["First".to_owned(), "Second".to_owned()]
        );
    }

    #[test]
    fn skips_malformed_and_oversized_records() {
        let response = json!({
            "default_sets": [false, 1, 2],
            "sets": {
                "1": {"emoticons": true},
                "2": {"emoticons": [
                    {"name": "UnknownVisibility", "public": true},
                    {"name": "UnknownAccess", "hidden": false},
                    {"name": "InvalidFlags", "public": true, "hidden": false, "modifier_flags": "1"},
                    {"name": "x".repeat(MAX_CODE_BYTES + 1), "public": true, "hidden": false},
                    {"name": "Valid", "public": true, "hidden": false, "modifier_flags": null}
                ]}
            }
        });

        assert_eq!(codes(&response), vec!["Valid".to_owned()]);
        assert!(codes(&json!({"sets": response["sets"]})).is_empty());
    }

    #[test]
    fn counts_filtered_records_toward_the_scan_limit() {
        let mut records = vec![Value::Null; MAX_EMOTE_RECORDS];
        records.push(json!({"name": "Late", "public": true, "hidden": false}));
        let response = json!({
            "default_sets": [1],
            "sets": {"1": {"emoticons": records}}
        });

        assert!(codes(&response).is_empty());
    }
}
