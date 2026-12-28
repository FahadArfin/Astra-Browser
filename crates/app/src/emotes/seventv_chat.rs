//! Anonymous 7TV still images for Astra's opt-in Twitch chat display.

use std::{collections::BTreeMap, num::NonZeroU64, sync::atomic::AtomicBool};

use serde::Deserialize;
use serde_json::value::RawValue;

use super::{
    ffz, request,
    seventv::{self, EmoteId},
};

const CDN: &str = "https://cdn.7tv.app/emote/";
const MAX_SET_ENTRIES: usize = 1024;
const MAX_IMAGE_DIMENSION: u16 = 256;
const ACTIVE_OVERLAY: u32 = 1;
const PRIVATE: u32 = 1 << 0;
const ZERO_WIDTH: u32 = 1 << 8;
const LIVE: u8 = 3;

type SetImages = BTreeMap<String, Option<String>>;

pub(super) fn load(
    login: &str,
    closed: &AtomicBool,
) -> Result<Vec<(String, String)>, &'static str> {
    if !ffz::valid_login(login) {
        return Err("The Twitch channel login is invalid.");
    }
    let twitch_id = request::get_json(&ffz::login_endpoint(login), closed, |body| {
        ffz::twitch_id_from_room(body, login)
    })?
    .ok_or("FrankerFaceZ did not find a matching Twitch channel.")?;
    let channel_endpoint = format!("{}{twitch_id}", seventv::CHANNEL_API);
    let channel = request::get_optional_large_catalog(&channel_endpoint, closed, |body| {
        channel_images(body, twitch_id)
    })?
    .unwrap_or_default();
    let global = request::get_json(seventv::API, closed, global_images)?;
    Ok(merge_images(global, channel))
}

fn global_images(body: &[u8]) -> serde_json::Result<SetImages> {
    serde_json::from_slice::<Catalog<'_>>(body).map(Catalog::into_images)
}

fn channel_images(body: &[u8], twitch_id: NonZeroU64) -> serde_json::Result<SetImages> {
    let channel: Channel<'_> = serde_json::from_slice(body)?;
    if channel.platform != "TWITCH" || channel.id != twitch_id.to_string() {
        return Err(serde::de::Error::custom("7TV returned a different channel"));
    }
    Ok(channel
        .emote_set
        .map_or_else(BTreeMap::new, Catalog::into_images))
}

fn merge_images(mut global: SetImages, channel: SetImages) -> Vec<(String, String)> {
    // Use channel aliases, even when an alias would need unsupported behavior
    // such as a zero-width overlay. In that case its original text should stay.
    global.extend(channel);
    global
        .into_iter()
        .filter_map(|(code, image)| image.map(|image| (code, image)))
        .collect()
}

#[derive(Deserialize)]
struct Channel<'a> {
    id: &'a str,
    platform: &'a str,
    #[serde(borrow)]
    emote_set: Option<Catalog<'a>>,
}

#[derive(Deserialize)]
struct Catalog<'a> {
    #[serde(borrow)]
    emotes: Vec<&'a RawValue>,
}

impl Catalog<'_> {
    fn into_images(self) -> SetImages {
        let mut images = BTreeMap::new();
        for row in self.emotes.into_iter().take(MAX_SET_ENTRIES) {
            let Ok(entry) = serde_json::from_str::<Entry<'_>>(row.get()) else {
                continue;
            };
            let Some(code) = seventv::active_code(entry.name)
                .filter(|code| !code.chars().any(|ch| ch.is_whitespace() || ch.is_control()))
            else {
                continue;
            };
            images.entry(code).or_insert_with(|| entry.image_url());
        }
        images
    }
}

#[derive(Deserialize)]
struct Entry<'a> {
    #[serde(borrow)]
    name: &'a RawValue,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    flags: Option<u32>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

impl Entry<'_> {
    fn image_url(&self) -> Option<String> {
        if self.flags? & ACTIVE_OVERLAY != 0 {
            return None;
        }
        let id = EmoteId::parse(self.id?)?;
        let asset: Asset<'_> = serde_json::from_str(self.data?.get()).ok()?;
        if asset.lifecycle != LIVE
            || !asset.listed
            || asset.flags & (PRIVATE | ZERO_WIDTH) != 0
            || EmoteId::parse(asset.id)?.as_str() != id.as_str()
        {
            return None;
        }
        let file = asset
            .host
            .files
            .into_iter()
            .filter_map(|file| serde_json::from_str::<ImageFile<'_>>(file.get()).ok())
            .find_map(ImageFile::static_webp)?;
        Some(format!("{CDN}{}/{file}", id.as_str()))
    }
}

#[derive(Deserialize)]
struct Asset<'a> {
    #[serde(borrow)]
    id: &'a RawValue,
    flags: u32,
    lifecycle: u8,
    listed: bool,
    #[serde(borrow)]
    host: ImageHost<'a>,
}

#[derive(Deserialize)]
struct ImageHost<'a> {
    #[serde(borrow)]
    files: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct ImageFile<'a> {
    name: &'a str,
    static_name: Option<&'a str>,
    width: u16,
    height: u16,
    frame_count: Option<u32>,
}

impl ImageFile<'_> {
    fn static_webp(self) -> Option<&'static str> {
        if self.name != "1x.webp"
            || !(1..=MAX_IMAGE_DIMENSION).contains(&self.width)
            || !(1..=MAX_IMAGE_DIMENSION).contains(&self.height)
        {
            return None;
        }
        // Match the public API's still rendition and rebuild its HTTPS address.
        // Provider-supplied origins, paths and arbitrary filenames are ignored.
        match (self.static_name, self.frame_count) {
            (Some("1x_static.webp"), _) => Some("1x_static.webp"),
            (Some("1x.webp") | None, Some(1)) => Some("1x.webp"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const GLOBAL_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    const CHANNEL_ID: &str = "60a115d3ae3bdf669d182b30";

    fn emote(alias: &str, id: &str) -> Value {
        json!({
            "name": alias,
            "id": id,
            "flags": 0,
            "data": {
                "id": id,
                "name": "CanonicalName",
                "flags": 0,
                "listed": true,
                "lifecycle": 3,
                "host": {
                    "url": "//untrusted.invalid/ignored",
                    "files": [{
                        "name": "1x.webp",
                        "static_name": "1x_static.webp",
                        "width": 40, "height": 32, "frame_count": 4
                    }]
                }
            }
        })
    }

    #[test]
    fn channel_aliases_take_precedence_and_only_still_public_images_render() {
        let mut overlay = emote("Overlay", CHANNEL_ID);
        overlay["flags"] = json!(1);
        let mut private = emote("Private", GLOBAL_ID);
        private["data"]["flags"] = json!(PRIVATE);
        let mut unlisted = emote("Unlisted", GLOBAL_ID);
        unlisted["data"]["listed"] = json!(false);
        let mut filename = emote("InvalidFile", GLOBAL_ID);
        filename["data"]["host"]["files"][0]["static_name"] = json!("../untrusted.webp");
        let global = global_images(
            &serde_json::to_vec(&json!({"emotes": [
                emote("Shared", GLOBAL_ID), emote("Overlay", GLOBAL_ID),
                emote("Global", GLOBAL_ID), private, unlisted, filename,
                emote("Bad Id", GLOBAL_ID), emote("BadId", "https://untrusted.invalid")
            ]}))
            .unwrap(),
        )
        .unwrap();
        let channel = channel_images(
            &serde_json::to_vec(&json!({
                "id": "42", "platform": "TWITCH",
                "emote_set": {"emotes": [emote("Shared", CHANNEL_ID), overlay]}
            }))
            .unwrap(),
            NonZeroU64::new(42).unwrap(),
        )
        .unwrap();
        assert_eq!(
            merge_images(global, channel),
            [
                (
                    String::from("Global"),
                    format!("{CDN}{GLOBAL_ID}/1x_static.webp")
                ),
                (
                    String::from("Shared"),
                    format!("{CDN}{CHANNEL_ID}/1x_static.webp")
                ),
            ]
        );
        assert!(channel_images(
            br#"{"platform":"TWITCH","id":"43","emote_set":null}"#,
            NonZeroU64::new(42).unwrap(),
        )
        .is_err());
    }

    #[test]
    #[ignore = "requests public catalogs from FrankerFaceZ and 7TV"]
    fn public_twitch_7tv_catalog() {
        let entries = load("ninja", &AtomicBool::new(false)).unwrap();
        // These are recognizable aliases from the public global and channel sets.
        // A provider catalog change can require updating these test witnesses.
        for code in ["gachiGASM", "SUSSY"] {
            let (_, image) = entries
                .iter()
                .find(|entry| entry.0 == code)
                .unwrap_or_else(|| panic!("Expected public 7TV alias {code}"));
            assert!(image.starts_with(CDN));
            assert!(image.ends_with("/1x.webp") || image.ends_with("/1x_static.webp"));
        }
    }
}
