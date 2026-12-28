//! Media protocol input shared by the one-shot snapshot and live watcher.
//! Keep just the envelope and one record in memory while reducing a batch.

use super::MAX_EVENT;
use serde::{
    de::{Error, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::value::RawValue;
use std::{borrow::Cow, fmt, ops::Deref};
use webview2_com::{
    CoTaskMemPWSTR,
    Microsoft::Web::WebView2::Win32::ICoreWebView2DevToolsProtocolEventReceivedEventArgs,
};
use windows::core::PWSTR;

// Keep the COM allocation alive for the parser without transferring its
// ownership to Rust's allocator. Only this module constructs the ASCII case.
enum Payload {
    Ascii {
        _owner: CoTaskMemPWSTR<'static>,
        data: *const u8,
        len: usize,
    },
    Unicode(String),
}

impl Deref for Payload {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Ascii { data, len, .. } => {
                // SAFETY: read checked every code unit before packing the
                // ASCII prefix. The sole owner lives for this entire borrow.
                unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(*data, *len)) }
            }
            Self::Unicode(text) => text,
        }
    }
}

pub(super) fn read(
    args: Option<ICoreWebView2DevToolsProtocolEventReceivedEventArgs>,
    remaining: usize,
) -> Option<impl Deref<Target = str>> {
    let limit = remaining.min(MAX_EVENT);
    if limit == 0 {
        return None;
    }
    let mut raw = PWSTR::null();
    let result = unsafe { args?.ParameterObjectAsJson(&mut raw) };
    let owner = CoTaskMemPWSTR::from(raw);
    result.ok()?;
    if raw.is_null() {
        return None;
    }
    // SAFETY: WebView2 supplied a terminated caller-owned COM allocation.
    let units = unsafe { raw.as_wide() };
    if units.len() > limit {
        return None;
    }
    // Media lifecycle and D3D messages usually contain only ASCII. Narrow
    // those in place to avoid a second event-sized buffer during playback.
    if units.iter().all(|&unit| unit <= 0x7f) {
        let len = units.len();
        let data = raw.as_ptr().cast::<u8>();
        // SAFETY: No shared reference to the units is used again on this
        // branch. The allocation has at least len initialized u16 elements.
        // Windows stores each low byte first. Forward writes never overwrite
        // an unread unit. CoTaskMemFree needs only the original base address.
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, len * 2) };
        for i in 1..len {
            bytes[i] = bytes[i * 2];
        }
        return Some(Payload::Ascii {
            _owner: owner,
            data,
            len,
        });
    }
    // UTF-16 units alone do not bound the byte count for non-ASCII strings.
    let chars = || char::decode_utf16(units.iter().copied());
    let bytes = chars().try_fold(0, |n, ch| {
        let n = n + ch.ok()?.len_utf8();
        (n <= limit).then_some(n)
    })?;
    let mut text = String::with_capacity(bytes);
    for ch in chars() {
        text.push(ch.ok()?);
    }
    Some(Payload::Unicode(text))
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
