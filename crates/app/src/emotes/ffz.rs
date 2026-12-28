use std::{borrow::Cow, fmt, num::NonZeroU64};

use serde::{
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;
use url::Url;

pub(super) const API: &str = "https://api.frankerfacez.com/v1/set/global";
const ROOM_API: &str = "https://api.frankerfacez.com/v1/room/";
const ROOM_ID_API: &str = "https://api.frankerfacez.com/v1/room/id/";
const EMOTE_PAGE: &str = "https://www.frankerfacez.com/emoticon/";

const MAX_DEFAULT_SETS: usize = 64;
const MAX_EMOTE_RECORDS: usize = 10_000;
const MAX_CODE_BYTES: usize = 128;
const HIDDEN_MODIFIER: u64 = 1;

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    let login = input.strip_prefix('@').unwrap_or(input);
    if valid_login(login) {
        return Some(login_endpoint(login));
    }
    if input.len() > 8192 {
        return None;
    }

    // Use only the login from a Twitch channel or chat link. The request still goes
    // to the fixed FrankerFaceZ API and never includes link parameters.
    let url = Url::parse(input).ok()?;
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().strip_prefix('/')?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let login = match url.host_str()? {
        "twitch.tv" | "www.twitch.tv" | "m.twitch.tv" => match path.split_once('/') {
            None => path,
            Some(("popout" | "embed", tail)) => tail.strip_suffix("/chat")?,
            Some((login, "chat")) => login,
            _ => return None,
        },
        "dashboard.twitch.tv" => path
            .strip_prefix("popout/u/")?
            .strip_suffix("/stream-manager/chat")?,
        _ => return None,
    };
    valid_login(login).then(|| login_endpoint(login))
}

pub(super) fn valid_login(login: &str) -> bool {
    !login.is_empty()
        && login.len() <= 25
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) fn current_channel_login(address: &str) -> Option<String> {
    use model::player::{self, Target};

    match player::local(address).or_else(|| player::from_site(address))? {
        Target::Twitch(login) => Some(login),
        Target::YouTube(_) | Target::Vod(_) => None,
    }
}

pub(super) fn login_endpoint(login: &str) -> String {
    let mut endpoint = format!("{ROOM_API}{login}");
    endpoint[ROOM_API.len()..].make_ascii_lowercase();
    endpoint
}

pub(super) fn channel_id_endpoint(input: &str) -> Option<String> {
    let id = decimal_id(input)?;
    Some(format!("{ROOM_ID_API}{id}"))
}

fn decimal_id(input: &str) -> Option<NonZeroU64> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    input.parse().ok()
}

pub(super) fn twitch_id_from_room(
    body: &[u8],
    expected_login: &str,
) -> serde_json::Result<Option<NonZeroU64>> {
    #[derive(Deserialize)]
    struct Response<'a> {
        #[serde(borrow)]
        room: Option<&'a RawValue>,
    }

    #[derive(Deserialize)]
    struct RoomIdentity<'a> {
        #[serde(borrow)]
        id: Option<&'a RawValue>,
        #[serde(borrow)]
        twitch_id: Option<&'a RawValue>,
    }

    if body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Ok(None);
    }
    let Response { room } = serde_json::from_slice(body)?;
    let Some(room) = room.filter(|room| room.get().starts_with('{')) else {
        return Ok(None);
    };
    let room: RoomIdentity<'_> = serde_json::from_str(room.get())?;
    let login = room.id.and_then(|id| bounded_text(id, 25));
    if !login.is_some_and(|login| login.eq_ignore_ascii_case(expected_login)) {
        return Ok(None);
    }
    let id = room.twitch_id.and_then(|value| {
        let token = value.get();
        if token.starts_with('"') {
            decimal_id(&bounded_text(value, 20)?)
        } else if token.len() <= 20 {
            decimal_id(token)
        } else {
            None
        }
    });
    Ok(id)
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
    emoticons: Option<&'a RawValue>,
}

pub(super) struct Emote {
    pub(super) code: String,
    pub(super) id: Option<EmoteId>,
}

#[derive(Clone, Copy)]
pub(super) struct EmoteId(NonZeroU64);

impl EmoteId {
    pub(super) fn page_url(self, code: &str) -> String {
        let mut url = Url::parse(EMOTE_PAGE).expect("fixed FrankerFaceZ page URL");
        url.path_segments_mut()
            .expect("FrankerFaceZ page URL has path segments")
            .pop_if_empty()
            .push(&format!("{}-{code}", self.0));
        url.into()
    }
}

#[derive(Deserialize)]
struct EmoteRecord<'a> {
    #[serde(borrow)]
    name: &'a RawValue,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    hidden: bool,
    modifier_flags: Option<u64>,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct JsonText<'a>(#[serde(borrow)] Cow<'a, str>);

fn bounded_text(raw: &RawValue, max: usize) -> Option<Cow<'_, str>> {
    let token = raw.get();
    // A JSON escape can use six bytes per decoded byte, plus the enclosing quotes.
    if !token.starts_with('"') || token.len() > max * 6 + 2 {
        return None;
    }
    let JsonText(text) = serde_json::from_str(token).ok()?;
    (!text.is_empty() && text.len() <= max).then_some(text)
}

pub(super) fn channel_emotes(bytes: &[u8]) -> serde_json::Result<Vec<Emote>> {
    // Login and Twitch ID lookups return the same room and sets envelope.
    let catalog: Catalog<'_> = serde_json::from_slice(bytes)?;
    let room_set = catalog
        .room
        .and_then(object::<Room<'_>>)
        .and_then(|room| set_id(room.set));
    collect_emotes(catalog.sets, room_set.as_slice())
}

pub(super) fn emotes(bytes: &[u8]) -> serde_json::Result<Vec<Emote>> {
    // The response can include additional sets reserved for individual users.
    let catalog: Catalog<'_> = serde_json::from_slice(bytes)?;
    let Some(default_sets) = catalog
        .default_sets
        .filter(|raw| raw.get().starts_with('['))
    else {
        return Ok(Vec::new());
    };
    let mut ids = [0; MAX_DEFAULT_SETS];
    let mut count = 0;
    scan_array(default_sets, MAX_DEFAULT_SETS, |entry| {
        let Some(id) = set_id(entry) else {
            return;
        };
        if !ids[..count].contains(&id) {
            ids[count] = id;
            count += 1;
        }
    })?;
    collect_emotes(catalog.sets, &ids[..count])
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
        let JsonText(id) = serde_json::from_str(json).ok()?;
        return id.parse().ok();
    }
    json.parse().ok()
}

fn collect_emotes(sets: Option<&RawValue>, ids: &[u64]) -> serde_json::Result<Vec<Emote>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let Some(sets) = sets.filter(|raw| raw.get().starts_with('{')) else {
        return Ok(Vec::new());
    };
    let mut json = serde_json::Deserializer::from_str(sets.get());
    let selected = json.deserialize_map(SelectSets(ids))?;
    json.end()?;
    let mut emotes = Vec::new();
    let mut remaining = MAX_EMOTE_RECORDS;
    for set in selected.into_iter().flatten() {
        let Some(list) = object::<Set<'_>>(set)
            .and_then(|set| set.emoticons)
            .filter(|raw| raw.get().starts_with('['))
        else {
            continue;
        };
        remaining -= scan_array(list, remaining, |record| {
            if let Some(emote) = parse_emote(record) {
                emotes.push(emote);
            }
        })?;
        if remaining == 0 {
            break;
        }
    }
    Ok(emotes)
}

struct SelectSets<'a>(&'a [u64]);

impl<'de> Visitor<'de> for SelectSets<'_> {
    type Value = [Option<&'de RawValue>; MAX_DEFAULT_SETS];

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map of FrankerFaceZ emote sets")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        // Index only the selected sets and retain their declared order.
        let mut selected = [None; MAX_DEFAULT_SETS];
        while let Some(JsonText(key)) = map.next_key()? {
            let id = match key.as_bytes() {
                [b'0'] => Some(0),
                [b'1'..=b'9', ..] => key.parse::<u64>().ok(),
                _ => None,
            };
            if let Some(index) = id.and_then(|id| self.0.iter().position(|set| *set == id)) {
                selected[index] = Some(map.next_value()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(selected)
    }
}

fn scan_array<'de>(
    raw: &'de RawValue,
    limit: usize,
    read_entry: impl FnMut(&'de RawValue),
) -> serde_json::Result<usize> {
    let mut json = serde_json::Deserializer::from_str(raw.get());
    let count = json.deserialize_seq(ArrayScanner { limit, read_entry })?;
    json.end()?;
    Ok(count)
}

struct ArrayScanner<F> {
    limit: usize,
    read_entry: F,
}

impl<'de, F: FnMut(&'de RawValue)> Visitor<'de> for ArrayScanner<F> {
    type Value = usize;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a FrankerFaceZ array")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<usize, A::Error> {
        for index in 0..self.limit {
            let Some(entry) = seq.next_element::<&RawValue>()? else {
                return Ok(index);
            };
            (self.read_entry)(entry);
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(self.limit)
    }
}

fn parse_emote(raw: &RawValue) -> Option<Emote> {
    let emote: EmoteRecord<'_> = object(raw)?;
    // The declared sets determine chat availability. The provider's `public`
    // flag controls adding the emote to other collections.
    if emote.hidden || emote.modifier_flags.unwrap_or(0) & HIDDEN_MODIFIER != 0 {
        return None;
    }
    let code = bounded_text(emote.name, MAX_CODE_BYTES)?;
    let id = emote.id.and_then(|id| id.get().parse().ok()).map(EmoteId);
    Some(Emote {
        code: code.into_owned(),
        id,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    #[test]
    fn ffz_room_lookup_requires_a_matching_login_and_decimal_id() {
        for id in ["42", r#""00042""#] {
            let response = format!(r#"{{"room":{{"id":"Channel_One","twitch_id":{id}}}}}"#);
            assert_eq!(
                twitch_id_from_room(response.as_bytes(), "channel_one")
                    .unwrap()
                    .map(NonZeroU64::get),
                Some(42)
            );
        }
        for response in [
            br#"{"room":{"id":"another_channel","twitch_id":42}}"#.as_slice(),
            br#"{"room":{"id":"channel_one","twitch_id":"42/extra"}}"#,
            br#"{"room":{"id":"channel_one","twitch_id":"https://api.betterttv.net/3/cached/users/twitch/42"}}"#,
            br#"{"room":{"id":"channel_one","twitch_id":"+42"}}"#,
            br#"{"room":{"id":"channel_one","twitch_id":0}}"#,
            br#"{"room":{"id":"channel_one","twitch_id":42e0}}"#,
            br#"{"room":{"id":"channel_one","twitch_id":18446744073709551616}}"#,
            br#"{"room":{"id":"channel_one","twitch_id":{"id":42}}}"#,
            br#"{"room":{"_id":42,"id":"channel_one"}}"#,
            br#"{"room":null}"#,
        ] {
            assert!(twitch_id_from_room(response, "channel_one")
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn ffz_room_identity_requires_named_objects() {
        for invalid in [
            br#" [["channel_one",42]] "#.as_slice(),
            br#" {"room":["channel_one",42]} "#,
            br#" {"rooms":[{"id":"channel_one","twitch_id":42}]} "#,
        ] {
            assert!(twitch_id_from_room(invalid, "channel_one")
                .unwrap()
                .is_none());
        }
        assert_eq!(
            twitch_id_from_room(
                br#" {"room": {"ignored": [true], "twitch_id": "0042", "id": "CHANNEL_ONE"}} "#,
                "channel_one",
            )
            .unwrap()
            .map(NonZeroU64::get),
            Some(42)
        );
        for conflicting in [
            br#"{"room":{"id":"channel_one","twitch_id":42,"twitch_id":43}}"#.as_slice(),
            br#"{"room":{"id":"channel_one","id":"other","twitch_id":42}}"#,
        ] {
            assert!(twitch_id_from_room(conflicting, "channel_one").is_err());
        }
    }

    fn codes(value: &Value) -> Vec<String> {
        emotes(&serde_json::to_vec(value).unwrap())
            .unwrap()
            .into_iter()
            .map(|emote| emote.code)
            .collect()
    }

    fn channel_codes(value: &Value) -> Vec<String> {
        channel_emotes(&serde_json::to_vec(value).unwrap())
            .unwrap()
            .into_iter()
            .map(|emote| emote.code)
            .collect()
    }

    #[test]
    fn links_use_only_the_positive_id_and_an_escaped_code() {
        let response = br#"{
            "default_sets":[9], "room":{"set":9}, "sets":{"9":{"emoticons":[
                {"name":"Code/\u00e9?#%","id":420,"hidden":false,
                 "url":"https://unexpected.example/"},
                {"name":"Zero","id":0,"hidden":false},
                {"name":"Negative","id":-4,"hidden":false},
                {"name":"Overflow","id":18446744073709551616,"hidden":false},
                {"name":"NonNumeric","id":"420","hidden":false},
                {"name":"Missing","hidden":false},
                {"name":"Hidden","id":421,"hidden":true}
            ]}}}"#;

        for decode in [emotes, channel_emotes] {
            let emotes = decode(response).unwrap();
            assert_eq!(emotes.len(), 6);
            let first = &emotes[0];
            assert_eq!(first.code, "Code/é?#%");
            assert_eq!(
                first.id.unwrap().page_url(&first.code),
                "https://www.frankerfacez.com/emoticon/420-Code%2F%C3%A9%3F%23%25"
            );
            assert!(emotes[1..].iter().all(|emote| emote.id.is_none()));
        }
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
                    {"name": "RoomOnly", "public": false, "hidden": false},
                    {"name": "Hidden", "public": false, "hidden": true},
                    {"name": "HiddenEffect", "public": false, "hidden": false, "modifier_flags": 1},
                    {"name": "UnknownVisibility", "public": true}
                ]}
            }
        });
        assert_eq!(channel_codes(&response), ["RoomCode", "RoomOnly"]);
        response["room"]["set"] = json!("9");
        assert_eq!(channel_codes(&response), ["RoomCode", "RoomOnly"]);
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
    fn suggests_twitch_channel_pages_and_focused_players() {
        for address in [
            "https://www.twitch.tv/Example_Stream?ref=example#chat",
            "https://io.github.fahadarfin.astrabrowser/twitch/example_stream",
        ] {
            let login = current_channel_login(address).unwrap();
            assert_eq!(login, "example_stream");
            assert_eq!(
                login_endpoint(&login),
                "https://api.frankerfacez.com/v1/room/example_stream"
            );
        }
        for address in [
            "https://www.twitch.tv/directory",
            "https://www.twitch.tv/videos/42",
            "https://io.github.fahadarfin.astrabrowser/vod/42",
            "https://user@www.twitch.tv/example_stream",
            "https://twitch.tv.example/example_stream",
            "https://www.youtube.com/watch?v=12345678901",
        ] {
            assert!(current_channel_login(address).is_none(), "{address}");
        }
    }

    #[test]
    fn accepts_twitch_chat_links_and_forwards_only_the_login() {
        for input in [
            "@Example_Stream",
            "https://m.twitch.tv/Example_Stream/chat",
            "https://www.twitch.tv/popout/Example_Stream/chat?popout=",
            "https://www.twitch.tv/embed/Example_Stream/chat?parent=example.com",
            "https://dashboard.twitch.tv/popout/u/Example_Stream/stream-manager/chat/?x=1#chat",
        ] {
            assert_eq!(
                channel_endpoint(input).as_deref(),
                Some("https://api.frankerfacez.com/v1/room/example_stream"),
                "{input}"
            );
        }

        for input in [
            "https://dashboard.twitch.tv/u/example_stream/stream-manager",
            "https://dashboard.twitch.tv/popout/u/example_stream/stream-manager/chat/archive",
            "https://dashboard.twitch.tv:123/popout/u/example_stream/stream-manager/chat",
            "https://dashboard.twitch.tv@other.example/popout/u/example_stream/stream-manager/chat",
            "https://www.twitch.tv/popout/another/example_stream/chat",
        ] {
            assert!(channel_endpoint(input).is_none(), "{input}");
        }
    }

    #[test]
    fn reads_visible_codes_in_default_set_order_with_any_collection_sharing_policy() {
        let response = json!({
            "default_sets": [9, "3", "9", 7],
            "sets": {
                "3": {"emoticons": [
                    {"name": "Second", "public": true, "hidden": false, "modifier_flags": 2},
                    {"name": "Hidden", "public": true, "hidden": true},
                    {"name": "HiddenEffect", "public": true, "hidden": false, "modifier_flags": 3},
                    {"name": "CollectionRestricted", "public": false, "hidden": false}
                ]},
                "5": {"emoticons": [{"name": "UserOnly", "public": true, "hidden": false}]},
                "9": {"emoticons": [{"name": "First", "public": true, "hidden": false}]}
            }
        });

        assert_eq!(
            codes(&response),
            ["First", "Second", "CollectionRestricted"]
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
