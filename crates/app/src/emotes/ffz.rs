use std::{borrow::Cow, collections::BTreeMap, num::NonZeroU64};

use serde::Deserialize;
use serde_json::value::RawValue;
use url::Url;

pub(super) const API: &str = "https://api.frankerfacez.com/v1/set/global";
const ROOM_API: &str = "https://api.frankerfacez.com/v1/room/";
const ROOM_ID_API: &str = "https://api.frankerfacez.com/v1/room/id/";

const MAX_DEFAULT_SETS: usize = 64;
const MAX_EMOTE_RECORDS: usize = 10_000;
const MAX_CODE_BYTES: usize = 128;
const HIDDEN_MODIFIER: u64 = 1;

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    if valid_login(input) {
        return Some(login_endpoint(input));
    }

    // Use only the login from a Twitch channel link. The request still goes
    // to the fixed FrankerFaceZ API and never includes link parameters.
    let url = Url::parse(input).ok()?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("twitch.tv" | "www.twitch.tv" | "m.twitch.tv")
        )
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().strip_prefix('/')?;
    let login = path.strip_suffix('/').unwrap_or(path);
    valid_login(login).then(|| login_endpoint(login))
}

fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 25
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn login_endpoint(login: &str) -> String {
    let mut endpoint = format!("{ROOM_API}{login}");
    endpoint[ROOM_API.len()..].make_ascii_lowercase();
    endpoint
}

pub(super) fn channel_id_endpoint(input: &str) -> Option<String> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let id = input.parse::<NonZeroU64>().ok()?;
    Some(format!("{ROOM_ID_API}{id}"))
}

#[derive(Deserialize)]
struct Catalog<'a> {
    #[serde(borrow)]
    default_sets: Option<&'a RawValue>,
    #[serde(borrow)]
    room: Option<&'a RawValue>,
    #[serde(borrow)]
    sets: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Room<'a> {
    #[serde(borrow)]
    set: &'a RawValue,
}

#[derive(Deserialize)]
struct Set<'a> {
    #[serde(borrow)]
    emoticons: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Emote<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    public: bool,
    hidden: bool,
    modifier_flags: Option<u64>,
}

pub(super) fn channel_codes(bytes: &[u8]) -> serde_json::Result<Vec<String>> {
    // Login and Twitch ID lookups return the same room and sets envelope.
    let catalog: Catalog<'_> = serde_json::from_slice(bytes)?;
    let room_set = catalog
        .room
        .and_then(object::<Room<'_>>)
        .and_then(|room| set_id(room.set));
    Ok(collect_codes(catalog.sets, room_set))
}

pub(super) fn codes(bytes: &[u8]) -> serde_json::Result<Vec<String>> {
    // The response can include additional sets reserved for individual users.
    let catalog: Catalog<'_> = serde_json::from_slice(bytes)?;
    let Some(default_sets) = catalog
        .default_sets
        .and_then(|raw| serde_json::from_str::<Vec<&RawValue>>(raw.get()).ok())
    else {
        return Ok(Vec::new());
    };
    let mut seen_sets = [0; MAX_DEFAULT_SETS];
    let mut seen_count = 0;
    let set_ids = default_sets
        .into_iter()
        .take(MAX_DEFAULT_SETS)
        .filter_map(set_id)
        .filter(|id| {
            if seen_sets[..seen_count].contains(id) {
                return false;
            }
            seen_sets[seen_count] = *id;
            seen_count += 1;
            true
        });
    Ok(collect_codes(catalog.sets, set_ids))
}

fn object<'a, T: Deserialize<'a>>(raw: &'a RawValue) -> Option<T> {
    let json = raw.get();
    if !json.starts_with('{') {
        return None;
    }
    serde_json::from_str(json).ok()
}

fn set_id(id: &RawValue) -> Option<u64> {
    let json = id.get();
    if json.starts_with('"') {
        return serde_json::from_str::<String>(json).ok()?.parse().ok();
    }
    json.parse().ok()
}

fn collect_codes(sets: Option<&RawValue>, ids: impl IntoIterator<Item = u64>) -> Vec<String> {
    let mut ids = ids.into_iter().peekable();
    if ids.peek().is_none() {
        return Vec::new();
    }
    // Keep only borrowed slices for the sets. Decode records from the declared
    // sets without allocating image URLs, owner data, or other unused fields.
    let Some(sets) = sets.and_then(object::<BTreeMap<String, &RawValue>>) else {
        return Vec::new();
    };
    ids.filter_map(|id| sets.get(&id.to_string()))
        .filter_map(|set| object::<Set<'_>>(set))
        .flat_map(|set| set.emoticons)
        .take(MAX_EMOTE_RECORDS)
        .filter_map(public_code)
        .collect()
}

fn public_code(raw: &RawValue) -> Option<String> {
    let emote: Emote<'_> = object(raw)?;
    if !emote.public || emote.hidden || emote.modifier_flags.unwrap_or(0) & HIDDEN_MODIFIER != 0 {
        return None;
    }
    (!emote.name.is_empty() && emote.name.len() <= MAX_CODE_BYTES).then(|| emote.name.into_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn codes(value: &Value) -> Vec<String> {
        super::codes(&serde_json::to_vec(value).unwrap()).unwrap()
    }

    fn channel_codes(value: &Value) -> Vec<String> {
        super::channel_codes(&serde_json::to_vec(value).unwrap()).unwrap()
    }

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
