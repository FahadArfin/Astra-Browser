use std::{borrow::Cow, fmt, fmt::Write};

use serde::{
    de::{DeserializeSeed, Error, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;
use url::Url;

// Cached global endpoint used by the BetterTTV extension.
pub(super) const API: &str = "https://api.betterttv.net/3/cached/emotes/global";
pub(super) const CHANNEL_API: &str = "https://api.betterttv.net/3/cached/users/twitch/";
const YOUTUBE_CHANNEL_API: &str = "https://api.betterttv.net/3/cached/users/youtube/";
const MAX_RECORDS: usize = 10_000;
const ID_HEX_LEN: usize = 24;
const EMOTE_PAGE: &str = "https://betterttv.com/emotes/";
const EMOTE_IMAGE: &str = "https://cdn.betterttv.net/emote/";

pub(super) struct Emote {
    pub(super) code: String,
    pub(super) id: Option<EmoteId>,
}

#[derive(Clone, Copy)]
pub(super) struct EmoteId([u8; ID_HEX_LEN / 2]);

impl EmoteId {
    fn parse(text: &str) -> Option<Self> {
        if text.len() != ID_HEX_LEN {
            return None;
        }
        let mut bytes = [0; ID_HEX_LEN / 2];
        for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
            let high = char::from(pair[0]).to_digit(16)? as u8;
            let low = char::from(pair[1]).to_digit(16)? as u8;
            *byte = (high << 4) | low;
        }
        Some(Self(bytes))
    }

    pub(super) fn page_url(self) -> String {
        let mut url = String::with_capacity(EMOTE_PAGE.len() + ID_HEX_LEN);
        url.push_str(EMOTE_PAGE);
        self.write_hex(&mut url);
        url
    }

    pub(super) fn image_url(self) -> String {
        let mut url = String::with_capacity(EMOTE_IMAGE.len() + ID_HEX_LEN + 3);
        url.push_str(EMOTE_IMAGE);
        self.write_hex(&mut url);
        url.push_str("/1x");
        url
    }

    fn write_hex(self, url: &mut String) {
        for byte in self.0 {
            let _ = write!(url, "{byte:02x}");
        }
    }
}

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

pub(super) fn emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    global_emotes(response, Motion::Any)
}

pub(super) fn render_global_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    global_emotes(response, Motion::RenderStill)
}

fn global_emotes(response: &[u8], motion: Motion) -> serde_json::Result<Vec<Emote>> {
    let mut emotes = Vec::new();
    read_list(response, &mut emotes, MAX_RECORDS, motion)?;
    Ok(emotes)
}

pub(super) fn channel_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    read_channel(response, Scope::Both, Motion::Any)
}

pub(super) fn owned_channel_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    read_channel(response, Scope::Owned, Motion::Any)
}

pub(super) fn shared_channel_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    read_channel(response, Scope::Shared, Motion::Any)
}

pub(super) fn still_channel_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    read_channel(response, Scope::Both, Motion::Still)
}

pub(super) fn render_channel_emotes(response: &[u8]) -> serde_json::Result<Vec<Emote>> {
    read_channel(response, Scope::Both, Motion::RenderStill)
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
    RenderStill,
}

fn read_channel(response: &[u8], scope: Scope, motion: Motion) -> serde_json::Result<Vec<Emote>> {
    let mut json = serde_json::Deserializer::from_slice(response);
    let emotes = json.deserialize_map(ChannelList { scope, motion })?;
    json.end()?;
    Ok(emotes)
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
    type Value = Vec<Emote>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV channel response")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<Emote>, A::Error> {
        let mut emotes = Vec::new();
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
                remaining = map.next_value_seed(EmoteList {
                    emotes: &mut emotes,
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
            read_list(list.get().as_bytes(), &mut emotes, remaining, self.motion)
                .map_err(A::Error::custom)?;
        }
        Ok(emotes)
    }
}

fn read_list(
    response: &[u8],
    emotes: &mut Vec<Emote>,
    remaining: usize,
    motion: Motion,
) -> serde_json::Result<usize> {
    let mut json = serde_json::Deserializer::from_slice(response);
    let remaining = json.deserialize_seq(EmoteList {
        emotes,
        remaining,
        motion,
    })?;
    json.end()?;
    Ok(remaining)
}

struct EmoteList<'a> {
    emotes: &'a mut Vec<Emote>,
    remaining: usize,
    motion: Motion,
}

impl<'de> DeserializeSeed<'de> for EmoteList<'_> {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<usize, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for EmoteList<'_> {
    type Value = usize;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV emote array")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<usize, A::Error> {
        while self.remaining > 0 {
            let Some(emote) = seq.next_element_seed(EmoteVisitor(self.motion))? else {
                return Ok(self.remaining);
            };
            self.remaining -= 1;
            if let Some(emote) = emote {
                self.emotes.push(emote);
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
    Id,
    Animated,
    Modifier,
    #[serde(other)]
    Other,
}

struct EmoteVisitor(Motion);

impl<'de> DeserializeSeed<'de> for EmoteVisitor {
    type Value = Option<Emote>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Option<Emote>, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for EmoteVisitor {
    type Value = Option<Emote>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a BetterTTV emote record")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Option<Emote>, A::Error> {
        let mut code: Option<&RawValue> = None;
        let mut id: Option<&RawValue> = None;
        let mut still = false;
        let mut modifier = false;
        while let Some(field) = map.next_key()? {
            match field {
                EmoteField::Code => code = map.next_value()?,
                EmoteField::Id => id = map.next_value()?,
                EmoteField::Animated if !matches!(self.0, Motion::Any) => {
                    still = map.next_value::<&RawValue>()?.get() == "false";
                }
                EmoteField::Modifier if matches!(self.0, Motion::RenderStill) => {
                    modifier = map.next_value::<&RawValue>()?.get() != "false";
                }
                EmoteField::Animated | EmoteField::Modifier | EmoteField::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if matches!(self.0, Motion::Still) && !still {
            return Ok(None);
        }
        let Some(code) = code.and_then(|raw| bounded_text(raw, super::MAX_CODE_BYTES)) else {
            return Ok(None);
        };
        // Preserve the code when the renderer cannot show its image. An
        // unsupported channel emote can still shadow a global of the same name.
        let id = if matches!(self.0, Motion::RenderStill) && (!still || modifier) {
            None
        } else {
            id.and_then(|raw| bounded_text(raw, ID_HEX_LEN))
                .and_then(|text| EmoteId::parse(&text))
        };
        Ok(Some(Emote {
            code: code.into_owned(),
            id,
        }))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Option<Emote>, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Option<Emote>, E> {
        Ok(None)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Option<Emote>, E> {
        Ok(None)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Option<Emote>, E> {
        Ok(None)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Option<Emote>, E> {
        Ok(None)
    }

    fn visit_str<E>(self, _: &str) -> Result<Option<Emote>, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Option<Emote>, E> {
        Ok(None)
    }
}

fn bounded_text(raw: &RawValue, max: usize) -> Option<Cow<'_, str>> {
    let encoded = raw.get();
    // A JSON string can expand each byte into at most six encoded bytes.
    if encoded.len() > max * 6 + 2 {
        return None;
    }
    let text = encoded.strip_prefix('"')?.strip_suffix('"')?;
    let text = if text.contains('\\') {
        Cow::Owned(serde_json::from_str(encoded).ok()?)
    } else {
        Cow::Borrowed(text)
    };
    (!text.is_empty() && text.len() <= max).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendering_uses_validated_still_nonmodifier_images() {
        let rows = br#"[
            {"code":"Still", "id":"56e9f494fff3cc5c35e5287e", "animated":false},
            {"code":"Moving", "id":"56e9f494fff3cc5c35e5287e", "animated":true},
            {"code":"Modifier", "id":"56e9f494fff3cc5c35e5287e", "animated":false, "modifier":true},
            {"code":"InvalidId", "id":"https://evil.example/1x", "animated":false}
        ]"#;
        let emotes = render_global_emotes(rows).unwrap();
        assert_eq!(emotes.len(), 4);
        assert_eq!(
            emotes[0].id.unwrap().image_url(),
            "https://cdn.betterttv.net/emote/56e9f494fff3cc5c35e5287e/1x"
        );
        assert!(emotes[1..].iter().all(|emote| emote.id.is_none()));
    }

    fn codes(emotes: Vec<Emote>) -> Vec<String> {
        emotes.into_iter().map(|emote| emote.code).collect()
    }

    #[test]
    fn public_links_require_a_valid_provider_id_and_keep_code_only_results() {
        let entries = emotes(
            br#"[
            {"id":"60D49F3F8ED8B373E4218DB5","code":"Valid"},
            {"id":"\u00360d49f3f8ed8b373e4218db5","code":"Escaped"},
            {"id":"60d49f3f8ed8b373e4218d/5","code":"Unsafe"},
            {"id":127,"code":"Numeric"},
            {"id":null,"code":"Null"},
            {"code":"Missing"}
        ]"#,
        )
        .unwrap();
        const EXPECTED: &str = "https://betterttv.com/emotes/60d49f3f8ed8b373e4218db5";
        assert_eq!(entries[0].id.unwrap().page_url(), EXPECTED);
        assert_eq!(entries[1].id.unwrap().page_url(), EXPECTED);
        assert!(entries[2..].iter().all(|entry| entry.id.is_none()));
        assert_eq!(
            codes(entries),
            ["Valid", "Escaped", "Unsafe", "Numeric", "Null", "Missing"]
        );
    }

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
            codes(still_channel_emotes(response).unwrap()),
            ["StillOwned", "StillShared"]
        );
        assert_eq!(
            codes(channel_emotes(response).unwrap()),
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
            assert_eq!(
                codes(channel_emotes(response).unwrap()),
                ["Owned", "Shared"]
            );
            assert_eq!(codes(owned_channel_emotes(response).unwrap()), ["Owned"]);
            assert_eq!(codes(shared_channel_emotes(response).unwrap()), ["Shared"]);
        }
    }

    #[test]
    fn deferred_shared_list_obeys_remaining_record_budget() {
        let response = format!(
            r#"{{"sharedEmotes":[{{"code":"Shared"}}],"channelEmotes":[{}null]}}"#,
            "null,".repeat(MAX_RECORDS - 1)
        );

        assert!(channel_emotes(response.as_bytes()).unwrap().is_empty());
        assert_eq!(
            codes(shared_channel_emotes(response.as_bytes()).unwrap()),
            ["Shared"]
        );
    }
}
