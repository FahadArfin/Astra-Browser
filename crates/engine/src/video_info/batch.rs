//! Media protocol input shared by the one-shot snapshot and live watcher.
//! Keep just the envelope and one record in memory while reducing a batch.

use super::MAX_EVENT;
use serde::{
    de::{Error, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;
use std::{borrow::Cow, fmt};
use webview2_com::{
    CoTaskMemPWSTR,
    Microsoft::Web::WebView2::Win32::ICoreWebView2DevToolsProtocolEventReceivedEventArgs,
};
use windows::core::PWSTR;

pub(super) fn read(
    args: Option<ICoreWebView2DevToolsProtocolEventReceivedEventArgs>,
    remaining: usize,
) -> Option<String> {
    let limit = remaining.min(MAX_EVENT);
    if limit == 0 {
        return None;
    }
    let mut raw = PWSTR::null();
    let result = unsafe { args?.ParameterObjectAsJson(&mut raw) };
    let _owner = CoTaskMemPWSTR::from(raw);
    result.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: WebView2 supplied a terminated string owned until return.
    // Drop that allocation before parsing. UTF-16 units alone do not bound
    // the number of bytes needed for non-ASCII strings.
    let units = unsafe { raw.as_wide() };
    if units.len() > limit {
        return None;
    }
    let chars = || char::decode_utf16(units.iter().copied());
    let bytes = chars().try_fold(0, |n, ch| {
        let n = n + ch.ok()?.len_utf8();
        (n <= limit).then_some(n)
    })?;
    let mut text = String::with_capacity(bytes);
    for ch in chars() {
        text.push(ch.ok()?);
    }
    Some(text)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope<'a> {
    #[serde(borrow)]
    player_id: Cow<'a, str>,
    #[serde(borrow)]
    events: Option<&'a RawValue>,
    #[serde(borrow)]
    properties: Option<&'a RawValue>,
    #[serde(borrow)]
    messages: Option<&'a RawValue>,
}

pub(super) fn parse<'a>(
    payload: &'a str,
    field: &str,
    max_id: usize,
) -> Result<(Cow<'a, str>, &'a RawValue), ()> {
    let envelope: Envelope<'_> = serde_json::from_str(payload).map_err(|_| ())?;
    let id = envelope.player_id;
    if id.is_empty() || id.len() > max_id {
        return Err(());
    }
    let items = match field {
        "events" => envelope.events,
        "properties" => envelope.properties,
        "messages" => envelope.messages,
        _ => None,
    };
    Ok((id, items.ok_or(())?))
}

// Callers invalidate the whole observation on failure, including any records
// already visited. Never truncate the tail, which may contain a player stop.
pub(super) fn visit(
    items: &RawValue,
    reduce: impl FnMut(&str) -> Result<(), ()>,
) -> Result<(), ()> {
    visit_array(items.get(), reduce)
}

// Track lists can themselves be encoded as strings. Validate the end of
// the decoded list as well, so a valid prefix cannot hide a codec change.
pub(super) fn visit_array(
    items: &str,
    reduce: impl FnMut(&str) -> Result<(), ()>,
) -> Result<(), ()> {
    struct Records<F>(F);

    impl<'de, F: FnMut(&str) -> Result<(), ()>> Visitor<'de> for Records<F> {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an array of media records")
        }

        fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<(), A::Error> {
            while let Some(record) = seq.next_element::<&RawValue>()? {
                (self.0)(record.get()).map_err(|()| A::Error::custom("invalid media record"))?;
            }
            Ok(())
        }
    }

    let mut input = serde_json::Deserializer::from_str(items);
    input.deserialize_seq(Records(reduce)).map_err(|_| ())?;
    input.end().map_err(|_| ())
}
