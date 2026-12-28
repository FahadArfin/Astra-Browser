use std::fmt;

use serde::{
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;

use super::MAX_CODE_BYTES;

pub(super) const API: &str = "https://7tv.io/v3/emote-sets/global";
pub(super) const CHANNEL_API: &str = "https://7tv.io/v3/users/twitch/";
const KICK_CHANNEL_API: &str = "https://api.7tv.app/v3/users/kick/";
const SET_API: &str = "https://7tv.io/v3/emote-sets/";
const SET_PAGE: &str = "https://7tv.app/emote-sets/";
const PROFILE_API: &str = "https://api.7tv.app/v3/users/";
const PROFILE_PAGE: &str = "https://7tv.app/users/";
const EMOTE_PAGE: &str = "https://7tv.app/emotes/";
const LEGACY_ID_BYTES: usize = 24;
const MAX_ID_BYTES: usize = 26;
const MAX_RECORDS: usize = 10_000;
// A JSON escape can use six bytes per decoded byte, plus the enclosing quotes.
const MAX_ALIAS_TOKEN_BYTES: usize = MAX_CODE_BYTES * 6 + 2;

pub(super) fn channel_endpoint(input: &str) -> Option<String> {
    numeric_channel_endpoint(input, CHANNEL_API)
}

pub(super) fn kick_channel_endpoint(input: &str) -> Option<String> {
    numeric_channel_endpoint(input, KICK_CHANNEL_API)
}

fn numeric_channel_endpoint(input: &str, api: &str) -> Option<String> {
    if !input.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let channel_id = input.parse::<std::num::NonZeroU64>().ok()?;
    Some(format!("{api}{channel_id}"))
}

pub(super) fn set_endpoint(input: &str) -> Option<String> {
    let id = public_id(input, SET_PAGE, SET_API)?;
    Some(format!("{SET_API}{id}"))
}

pub(super) fn profile_endpoint(input: &str) -> Option<String> {
    let id = public_id(input, PROFILE_PAGE, PROFILE_API)?;
    Some(format!("{PROFILE_API}{id}"))
}

fn public_id<'a>(input: &'a str, page: &str, api: &str) -> Option<&'a str> {
    let id = input
        .strip_prefix(page)
        .or_else(|| input.strip_prefix(api))
        .map_or(input, |path| {
            let path = path.split_once(['?', '#']).map_or(path, |(path, _)| path);
            path.strip_suffix('/').unwrap_or(path)
        });
    valid_id(id).then_some(id)
}

fn valid_id(id: &str) -> bool {
    match id.len() {
        LEGACY_ID_BYTES => id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        MAX_ID_BYTES => id.bytes().all(|byte| {
            matches!(
                byte.to_ascii_uppercase(),
                b'0'..=b'9' | b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'T' | b'V'..=b'Z'
            )
        }),
        _ => false,
    }
}

pub(super) struct Emote {
    pub(super) code: String,
    pub(super) id: Option<EmoteId>,
}

#[derive(Clone, Copy)]
pub(super) struct EmoteId([u8; MAX_ID_BYTES]);

impl EmoteId {
    pub(super) fn parse(value: &RawValue) -> Option<Self> {
        let token = value.get();
        if token.len() > MAX_ID_BYTES * 6 + 2 {
            return None;
        }
        let mut id = token.strip_prefix('"')?.strip_suffix('"')?;
        let decoded;
        if id.contains('\\') {
            decoded = serde_json::from_str::<String>(token).ok()?;
            id = &decoded;
        }
        if !valid_id(id) {
            return None;
        }
        let mut bytes = [0; MAX_ID_BYTES];
        bytes[..id.len()].copy_from_slice(id.as_bytes());
        Some(Self(bytes))
    }

    pub(super) fn page_url(self) -> String {
        format!("{EMOTE_PAGE}{}", self.as_str())
    }

    pub(super) fn as_str(&self) -> &str {
        let len = if self.0[LEGACY_ID_BYTES] == 0 {
            LEGACY_ID_BYTES
        } else {
            MAX_ID_BYTES
        };
        std::str::from_utf8(&self.0[..len]).expect("validated ASCII emote ID")
    }
}

pub(super) fn channel_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    let channel: Channel = parse_catalog(response)?;
    Ok(channel.emote_set.unwrap_or_default().into_emotes())
}

pub(super) fn emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    let set: EmoteSet = parse_catalog(response)?;
    Ok(set.into_emotes())
}

pub(super) fn profile_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    let profile: Profile<'_> = parse_catalog(response)?;
    attached_emotes(profile.connections.and_then(|sets| sets.twitch))
}

pub(super) fn kick_profile_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    let profile: Profile<'_> = parse_catalog(response)?;
    attached_emotes(profile.connections.and_then(|sets| sets.kick))
}

fn attached_emotes(set: Option<&RawValue>) -> serde_json::Result<Vec<Emote>> {
    match set {
        Some(set) => serde_json::from_str::<EmoteSet>(set.get()).map(EmoteSet::into_emotes),
        None => Ok(Vec::new()),
    }
}

fn parse_catalog<'a, T: Deserialize<'a>>(response: &'a [u8]) -> serde_json::Result<T> {
    let json =
        std::str::from_utf8(response).map_err(<serde_json::Error as serde::de::Error>::custom)?;
    serde_json::from_str(json)
}

#[derive(Deserialize)]
struct Channel {
    emote_set: Option<EmoteSet>,
}

#[derive(Deserialize)]
struct Profile<'a> {
    #[serde(borrow)]
    connections: Option<ProfileSets<'a>>,
}

#[derive(Deserialize)]
struct ProfileConnection<'a> {
    platform: Option<ProfilePlatform>,
    #[serde(borrow)]
    emote_set: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum ProfilePlatform {
    Twitch,
    Kick,
    #[serde(other)]
    Other,
}

#[derive(Default)]
struct ProfileSets<'a> {
    twitch: Option<&'a RawValue>,
    kick: Option<&'a RawValue>,
}

impl<'de: 'a, 'a> Deserialize<'de> for ProfileSets<'a> {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_seq(ProfileSetList)
    }
}

struct ProfileSetList;

impl<'de> Visitor<'de> for ProfileSetList {
    type Value = ProfileSets<'de>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a list of 7TV profile connections")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut connections: A) -> Result<Self::Value, A::Error> {
        let mut sets = ProfileSets::default();
        while let Some(connection) = connections.next_element::<Option<ProfileConnection<'de>>>()? {
            let Some(ProfileConnection {
                platform: Some(platform),
                emote_set: Some(set),
            }) = connection
            else {
                continue;
            };
            match platform {
                ProfilePlatform::Twitch => sets.twitch.get_or_insert(set),
                ProfilePlatform::Kick => sets.kick.get_or_insert(set),
                ProfilePlatform::Other => continue,
            };
            if sets.twitch.is_some() && sets.kick.is_some() {
                // The profile can repeat its active set on every platform connection.
                while connections.next_element::<IgnoredAny>()?.is_some() {}
                break;
            }
        }
        Ok(sets)
    }
}

#[derive(Default, Deserialize)]
struct EmoteSet {
    emotes: Option<Aliases>,
}

impl EmoteSet {
    fn into_emotes(self) -> Vec<Emote> {
        self.emotes.map_or_else(Vec::new, |aliases| aliases.0)
    }
}

struct Aliases(Vec<Emote>);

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
        let mut emotes = Vec::new();
        for _ in 0..MAX_RECORDS {
            let Some(ActiveEmote(emote)) = entries.next_element()? else {
                return Ok(Aliases(emotes));
            };
            if let Some(emote) = emote {
                emotes.push(emote);
            }
        }
        while entries.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Aliases(emotes))
    }
}

struct ActiveEmote(Option<Emote>);

impl<'de> Deserialize<'de> for ActiveEmote {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_any(ActiveEmoteVisitor)
    }
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum EmoteField {
    Name,
    Id,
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
        // Decode only the active alias and top-level ID. Image and owner
        // metadata are skipped by the same response deserializer.
        let mut name = None;
        let mut duplicate_name = false;
        let mut id = None;
        while let Some(field) = fields.next_key()? {
            match field {
                EmoteField::Name if name.is_none() => name = Some(fields.next_value()?),
                EmoteField::Name => {
                    duplicate_name = true;
                    fields.next_value::<IgnoredAny>()?;
                }
                EmoteField::Id if id.is_none() => {
                    id = Some(EmoteId::parse(fields.next_value()?));
                }
                EmoteField::Id => {
                    id = Some(None);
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
        Ok(ActiveEmote(code.map(|code| Emote {
            code,
            id: id.flatten(),
        })))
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

pub(super) fn active_code(name: &RawValue) -> Option<String> {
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

    fn aliases(result: serde_json::Result<Vec<Emote>>) -> Vec<String> {
        result
            .unwrap()
            .into_iter()
            .map(|emote| emote.code)
            .collect()
    }

    #[test]
    fn kick_endpoint_accepts_only_a_numeric_user_id() {
        assert_eq!(
            kick_channel_endpoint("000123").as_deref(),
            Some("https://api.7tv.app/v3/users/kick/123")
        );
        for input in [
            "",
            "0",
            "-1",
            "+1",
            "123/456",
            "123?name=x",
            "https://kick.com/name",
            "18446744073709551616",
        ] {
            assert!(kick_channel_endpoint(input).is_none(), "accepted {input:?}");
        }
    }

    #[test]
    fn kick_channel_returns_top_level_active_aliases() {
        let response = br#"{
            "id": "123",
            "platform": "KICK",
            "emote_set": {"emotes": [{"name": "KickAlias", "data": {"name": "Canonical"}}]},
            "user": {"emote_sets": [{"emotes": [{"name": "Unlinked"}]}]}
        }"#;
        assert_eq!(aliases(channel_emotes(response)), ["KickAlias"]);
        assert!(channel_emotes(br#"{"platform":"KICK","emote_set":null}"#)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn kick_profile_returns_only_the_activated_kick_aliases() {
        let response = br#"{
            "connections": [
                {"platform": "TWITCH", "emote_set": {"emotes": [{"name": "TwitchAlias"}]}},
                {"platform": "KICK", "emote_set": null},
                {"emote_set": {"emotes": [{"name": "KickAlias"}]}, "platform": "KICK"},
                {"platform": "KICK", "emote_set": {"emotes": [{"name": "LaterAlias"}]}}
            ],
            "emote_sets": [{"emotes": [{"name": "UnlinkedAlias"}]}]
        }"#;
        assert_eq!(aliases(kick_profile_emotes(response)), ["KickAlias"]);
        assert_eq!(aliases(profile_emotes(response)), ["TwitchAlias"]);
        assert!(kick_profile_emotes(br#"{"connections":[{"platform":"TWITCH","emote_set":{"emotes":[{"name":"TwitchOnly"}]}}]}"#)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn profile_endpoint_uses_only_the_validated_user_id() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let expected = "https://api.7tv.app/v3/users/01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert_eq!(profile_endpoint(id).as_deref(), Some(expected));
        assert_eq!(
            profile_endpoint("https://7tv.app/users/01ARZ3NDEKTSV4RRFFQ69G5FAV/?tab=sets#active")
                .as_deref(),
            Some(expected)
        );
        assert!(
            profile_endpoint("https://7tv.app.example/users/01ARZ3NDEKTSV4RRFFQ69G5FAV").is_none()
        );
        assert!(
            profile_endpoint("https://7tv.app/emote-sets/01ARZ3NDEKTSV4RRFFQ69G5FAV").is_none()
        );
    }

    #[test]
    fn profile_returns_only_the_first_attached_twitch_set() {
        let profile = br#"{
            "connections": [
                {"platform": "KICK", "emote_set": {"emotes": [{"name": "KickAlias"}]}},
                {"platform": "TWITCH", "emote_set": null},
                {"emote_set": {"emotes": [{"name": "TwitchAlias"}]}, "platform": "TWITCH"},
                {"platform": "TWITCH", "emote_set": {"emotes": [{"name": "OtherAlias"}]}}
            ],
            "emote_sets": [{"emotes": [{"name": "UnlinkedAlias"}]}]
        }"#;
        assert_eq!(aliases(profile_emotes(profile)), ["TwitchAlias"]);
        assert!(profile_emotes(br#"{"connections":[{"platform":"KICK"}]}"#)
            .unwrap()
            .is_empty());
    }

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
            aliases(emotes(&serde_json::to_vec(&set).unwrap())),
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
            aliases(emotes(&serde_json::to_vec(&set).unwrap())),
            ["ValidAlias"]
        );
        assert!(emotes(br#"{"emotes":{"name":"NotASet"}}"#).is_err());
        assert!(emotes(br#"{"status":"Service unavailable"}"#)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn links_use_validated_active_ids_and_skip_ambiguous_or_malformed_ids() {
        let records = emotes(
            br#"{"emotes":[
                {"id":"60a115d3ae3bdf669d182b30","name":"LegacyAlias"},
                {"name":"CurrentAlias","id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"},
                {"id":"\u00360a115d3ae3bdf669d182b30","name":"EscapedAlias"},
                {"id":"60a115d3ae3bdf669d182b30","name":"DuplicateId",
                 "id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"},
                {"id":"60a115d3ae3bdf669d182/30","name":"BadId",
                 "data":{"id":"60a115d3ae3bdf669d182b30","name":"Canonical"}},
                {"id":{"unexpected":"value"},"name":"ObjectId"},
                {"name":"NoId"}
            ]}"#,
        )
        .unwrap();
        let links: Vec<_> = records
            .iter()
            .map(|emote| (emote.code.as_str(), emote.id.map(EmoteId::page_url)))
            .collect();
        let legacy = Some("https://7tv.app/emotes/60a115d3ae3bdf669d182b30".to_owned());
        assert_eq!(
            links,
            [
                ("LegacyAlias", legacy.clone()),
                (
                    "CurrentAlias",
                    Some("https://7tv.app/emotes/01ARZ3NDEKTSV4RRFFQ69G5FAV".to_owned()),
                ),
                ("EscapedAlias", legacy),
                ("DuplicateId", None),
                ("BadId", None),
                ("ObjectId", None),
                ("NoId", None),
            ]
        );
    }

    #[test]
    fn channel_and_profile_catalogs_keep_only_their_own_emote_links() {
        let channel = br#"{
            "emote_set": {"emotes": [
                {"name": "Attached", "id": "60a115d3ae3bdf669d182b30", "data": {"id": "01ARZ3NDEKTSV4RRFFQ69G5FAV"}},
                {"name": "NestedOnly", "data": {"id": "60a115d3ae3bdf669d182b30"}},
                {"name": "EncodedSeparator", "id": "60a115d3ae3bdf669d182\u002f30"},
                {"name": "DuplicateField", "id": "60a115d3ae3bdf669d182b30", "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV"}
            ]}
        }"#;
        let entries = channel_emotes(channel).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.code.as_str())
                .collect::<Vec<_>>(),
            [
                "Attached",
                "NestedOnly",
                "EncodedSeparator",
                "DuplicateField"
            ]
        );
        assert_eq!(
            entries[0].id.unwrap().page_url(),
            "https://7tv.app/emotes/60a115d3ae3bdf669d182b30"
        );
        assert!(entries[1..].iter().all(|entry| entry.id.is_none()));

        let profile = br#"{
            "connections": [
                {"platform": "KICK", "emote_set": {"emotes": [{"name": "SharedAlias", "id": "01ARZ3NDEKTSV4RRFFQ69G5FAV"}]}},
                {"platform": "TWITCH", "emote_set": {"emotes": [{"name": "SharedAlias", "id": "60a115d3ae3bdf669d182b30"}]}}
            ]
        }"#;
        let twitch = profile_emotes(profile).unwrap();
        let kick = kick_profile_emotes(profile).unwrap();
        assert_eq!(twitch.len(), 1);
        assert_eq!(kick.len(), 1);
        assert_eq!(twitch[0].code, "SharedAlias");
        assert_eq!(kick[0].code, "SharedAlias");
        assert_eq!(
            twitch[0].id.unwrap().page_url(),
            "https://7tv.app/emotes/60a115d3ae3bdf669d182b30"
        );
        assert_eq!(
            kick[0].id.unwrap().page_url(),
            "https://7tv.app/emotes/01ARZ3NDEKTSV4RRFFQ69G5FAV"
        );
    }
}
