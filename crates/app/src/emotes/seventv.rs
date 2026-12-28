use std::fmt;

use serde::{
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;

use super::MAX_CODE_BYTES;

pub(super) const API: &str = "https://7tv.io/v3/emote-sets/global";
const CHANNEL_API: &str = "https://7tv.io/v3/users/twitch/";
const KICK_CHANNEL_API: &str = "https://api.7tv.app/v3/users/kick/";
const SET_API: &str = "https://7tv.io/v3/emote-sets/";
const SET_PAGE: &str = "https://7tv.app/emote-sets/";
const PROFILE_API: &str = "https://api.7tv.app/v3/users/";
const PROFILE_PAGE: &str = "https://7tv.app/users/";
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
    valid.then_some(id)
}

pub(super) fn channel_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let channel: Channel = parse_catalog(response)?;
    Ok(channel.emote_set.unwrap_or_default().into_codes())
}

pub(super) fn codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let set: EmoteSet = parse_catalog(response)?;
    Ok(set.into_codes())
}

pub(super) fn profile_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let profile: Profile<'_> = parse_catalog(response)?;
    attached_codes(profile.connections.and_then(|sets| sets.twitch))
}

pub(super) fn kick_profile_codes(response: &[u8]) -> serde_json::Result<Vec<String>> {
    let profile: Profile<'_> = parse_catalog(response)?;
    attached_codes(profile.connections.and_then(|sets| sets.kick))
}

fn attached_codes(set: Option<&RawValue>) -> serde_json::Result<Vec<String>> {
    match set {
        Some(set) => serde_json::from_str::<EmoteSet>(set.get()).map(EmoteSet::into_codes),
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
        assert_eq!(channel_codes(response).unwrap(), ["KickAlias"]);
        assert!(channel_codes(br#"{"platform":"KICK","emote_set":null}"#)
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
        assert_eq!(kick_profile_codes(response).unwrap(), ["KickAlias"]);
        assert_eq!(profile_codes(response).unwrap(), ["TwitchAlias"]);
        assert!(kick_profile_codes(br#"{"connections":[{"platform":"TWITCH","emote_set":{"emotes":[{"name":"TwitchOnly"}]}}]}"#)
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
        assert_eq!(profile_codes(profile).unwrap(), ["TwitchAlias"]);
        assert!(profile_codes(br#"{"connections":[{"platform":"KICK"}]}"#)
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
