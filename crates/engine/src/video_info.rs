//! One-shot Media domain snapshot of a single, application-owned WebView.
//! Only fixed labels and bounded counts reach the UI. Never expose IDs, messages or URLs.
//! These limits cover Astra's diagnostics. WebView2 manages playback buffers.

mod batch;
mod playback_watch;
pub use playback_watch::PlaybackWatch;

use serde::Deserialize;
use serde_json::value::RawValue;
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    fmt::Write,
    rc::Rc,
    sync::Mutex,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, CoTaskMemPWSTR,
    DevToolsProtocolEventReceivedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2CallDevToolsProtocolMethodCompletedHandler,
        ICoreWebView2DevToolsProtocolEventReceivedEventArgs2,
        ICoreWebView2DevToolsProtocolEventReceiver, ICoreWebView2_11,
    },
};
use windows::{
    core::{w, Error, Interface, Result, HSTRING, PCWSTR, PWSTR},
    Win32::Foundation::E_FAIL,
};

const MAX_EVENT: usize = 128 * 1024;
// Bound the scratch space for unescaping an individual record.
const MAX_RECORD: usize = 32 * 1024;
const MAX_SNAPSHOT: usize = 512 * 1024;
const MAX_INSPECTIONS: usize = 4;
const MAX_PLAYERS: usize = 16;
const MAX_SOURCE_UNITS: usize = 32 * 1024;
const DIRECT_TEXTURE_BINDING: &str = "direct texture binding";
const TEXTURE_COPY: &str = "texture copy";
type Dictionary = &'static [(&'static str, &'static str)];
const CODECS: Dictionary = &[
    ("av1", "AV1"),
    ("dolbyvision", "Dolby Vision"),
    ("h264", "H.264"),
    ("hevc", "HEVC"),
    ("mpeg2video", "MPEG-2"),
    ("mpeg4", "MPEG-4"),
    ("theora", "Theora"),
    ("vp8", "VP8"),
    ("vp9", "VP9"),
];
const MARKERS: Dictionary = &[
    ("D3DVideoDecoder: Selected ARGB", "ARGB"),
    ("D3DVideoDecoder: Selected NV12", "NV12"),
    ("D3DVideoDecoder: Selected P010LE", "P010LE"),
    ("D3DVideoDecoder: Selected XB30", "XB30"),
    (
        "D3DVideoDecoder is binding textures",
        DIRECT_TEXTURE_BINDING,
    ),
    ("D3DVideoDecoder is copying textures", TEXTURE_COPY),
];
const _: () = assert!(CODECS.len() <= 16 && MARKERS.len() <= 16);

// Two inline masks per player. Duplicate reports never allocate new nodes.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct Labels(u16);

impl Labels {
    fn record(&mut self, dictionary: Dictionary, value: &str) -> bool {
        let Some(index) = dictionary.iter().position(|&(key, _)| key == value) else {
            return false;
        };
        self.0 |= 1 << index;
        true
    }

    fn iter(self, dictionary: Dictionary) -> impl Iterator<Item = &'static str> {
        dictionary
            .iter()
            .enumerate()
            .filter_map(move |(i, &(_, label))| (self.0 & (1 << i) != 0).then_some(label))
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }
}

const SCOPE: &str = "\n\nWebView2 reports decoder selection. Texture reports cover decoder output only. Later copies, overlays, GPU utilization and end-to-end zero-copy are unmeasured.";
const DECODERS: &[&str] = &[
    "D3D11VideoDecoder",
    "D3D12VideoDecoder",
    "MojoVideoDecoder",
    "FFmpegVideoDecoder",
    "VpxVideoDecoder",
    "Dav1dVideoDecoder",
    "MediaFoundationVideoDecoder",
    "GpuVideoDecoder",
    "VDAVideoDecoder",
];

// Keep only an allowlist index, including for names in selection messages.
// Never retain the stream configuration that can follow the decoder name.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Decoder(u8);

impl Decoder {
    fn parse(name: &str) -> Self {
        const _: () = assert!(DECODERS.len() < u8::MAX as usize);
        Self(
            DECODERS
                .iter()
                .position(|&s| s == name)
                .map_or(u8::MAX, |i| i as u8),
        )
    }

    fn label(self) -> &'static str {
        DECODERS
            .get(usize::from(self.0))
            .copied()
            .unwrap_or("Unavailable")
    }

    fn concrete(self) -> bool {
        matches!(
            self.label(),
            "D3D11VideoDecoder"
                | "D3D12VideoDecoder"
                | "FFmpegVideoDecoder"
                | "Dav1dVideoDecoder"
                | "VpxVideoDecoder"
        )
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Platform {
    Yes,
    No,
    Unavailable,
}

enum DecodePath {
    D3d11,
    D3d12,
    Software,
    Unknown,
}

enum TexturePath {
    Binding,
    Copy,
    Both,
    Unknown,
}

// Group only facts reported for the same player. A decoder replay has no
// reliable pairing between individual format messages and binding messages.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct TextureReport {
    codec: &'static str,
    format: &'static str,
    mode: &'static str,
}

fn reported_label(mut labels: impl Iterator<Item = &'static str>) -> &'static str {
    match (labels.next(), labels.next()) {
        (None, _) => "unknown",
        (Some(label), None) => label,
        _ => "multiple",
    }
}

// Each candidate contributes to one decoder bucket and, only for confirmed
// D3D decoders, one texture bucket. Never combine messages across players.
#[derive(Default)]
struct PlayerTotals {
    d3d: usize,
    software: usize,
    unknown: usize,
    binding: usize,
    copy: usize,
    both: usize,
    missing: usize,
    reports: Vec<(TextureReport, usize)>,
}

impl PlayerTotals {
    fn add(&mut self, player: &Player) {
        match player.decode_path() {
            DecodePath::D3d11 | DecodePath::D3d12 => {
                self.d3d += 1;
                let format = player.format_label();
                let mode = match player.texture_path() {
                    TexturePath::Binding => {
                        self.binding += 1;
                        DIRECT_TEXTURE_BINDING
                    }
                    TexturePath::Copy => {
                        self.copy += 1;
                        TEXTURE_COPY
                    }
                    TexturePath::Both => {
                        self.both += 1;
                        "binding and copy"
                    }
                    TexturePath::Unknown => {
                        self.missing += 1;
                        if matches!(format, "unknown" | "multiple") {
                            return;
                        }
                        "binding/copy unknown"
                    }
                };
                let report = TextureReport {
                    codec: player.track_label(),
                    format,
                    mode,
                };
                // At most MAX_PLAYERS small groups. Keep deterministic order
                // without allocating a full tree node for each playback state.
                match self.reports.binary_search_by(|(key, _)| key.cmp(&report)) {
                    Ok(i) => self.reports[i].1 += 1,
                    Err(i) => self.reports.insert(i, (report, 1)),
                }
            }
            DecodePath::Software => self.software += 1,
            DecodePath::Unknown => self.unknown += 1,
        }
    }

    fn append(&self, text: &mut String, group: &str) {
        let count = self.d3d + self.software + self.unknown;
        if count == 0 {
            return;
        }
        let _ = write!(
            text,
            "\n{group} ({count})    {} D3D, {} software, {} unknown",
            self.d3d, self.software, self.unknown
        );
        if self.d3d != 0 {
            let _ = write!(
                text,
                "\nD3D texture reports    {} direct binding only, {} copy only, {} both, {} unknown",
                self.binding, self.copy, self.both, self.missing
            );
            for (report, players) in &self.reports {
                let _ = write!(
                    text,
                    "\n    {players} × {} track / {} output / {}",
                    report.codec, report.format, report.mode
                );
            }
        }
    }
}

#[derive(Default)]
struct Snapshot {
    // A dedicated player usually contributes a single entry. Avoid allocating
    // a tree node with spare slots for the entire decoder state of each player.
    players: Vec<(Box<str>, Player)>,
    incomplete: bool,
    bytes: usize,
}

#[derive(Default, PartialEq)]
enum Playback {
    #[default]
    Unknown,
    Play,
    Paused,
    Suspended,
    Ended,
    Destroyed,
}

#[derive(Default)]
struct Player {
    playback: Playback,
    loaded: bool,
    changed: bool,
    tracks_seen: bool,
    no_video: bool,
    decoder: Option<Decoder>,
    selection: Option<Decoder>,
    platform: Option<Platform>,
    tracks: Tracks,
    markers: Labels,
    unidentified_format: bool,
    texture_ambiguous: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct CodedSize {
    width: u16,
    height: u16,
}

impl CodedSize {
    fn parse(raw: &RawValue) -> Option<Self> {
        fn dimension(value: &str) -> Option<u16> {
            if value.len() > 5 || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            value.parse().ok().filter(|v| (1..=16_384).contains(v))
        }
        let size = unpack(raw)?;
        let (width, height) = size.split_once('x')?;
        Some(Self {
            width: dimension(width)?,
            height: dimension(height)?,
        })
    }

    // Bytes of image data only. Pitch, GPU tiling, reference surfaces and
    // the number of copies are not exposed by the Media protocol.
    fn packed_bytes(self, format: &str) -> Option<u64> {
        let pixels = u64::from(self.width) * u64::from(self.height);
        match format {
            "NV12" | "P010LE" if (self.width | self.height) & 1 == 0 => {
                // 4:2:0 has one interleaved U/V pair per 2x2 block. P010
                // stores each 10-bit component in a 16-bit word.
                let samples = pixels + pixels / 2;
                Some(if format == "NV12" {
                    samples
                } else {
                    samples * 2
                })
            }
            "ARGB" | "XB30" => Some(pixels * 4),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Tracks {
    codecs: Labels,
    unidentified: bool,
    size: Option<CodedSize>,
}

impl Tracks {
    fn parse(json: &str) -> std::result::Result<Self, ()> {
        #[derive(Deserialize)]
        struct Track<'a> {
            #[serde(borrow, default)]
            codec: Cow<'a, str>,
            #[serde(borrow, rename = "coded size", alias = "coded_size")]
            size: Option<&'a RawValue>,
        }
        let mut tracks = Self::default();
        batch::visit_array(json, |entry| {
            if !entry.starts_with('{') {
                return Err(());
            }
            let track: Track<'_> = serde_json::from_str(entry).map_err(|_| ())?;
            // Multiple candidate tracks can share a codec yet have different
            // dimensions. Never pick a size based on array order.
            let size = track.size.and_then(CodedSize::parse);
            if tracks.codecs.is_empty() && !tracks.unidentified {
                tracks.size = size;
            } else if tracks.size != size {
                tracks.size = None;
            }
            tracks.unidentified |= !tracks.codecs.record(CODECS, &track.codec);
            Ok(())
        })?;
        Ok(tracks)
    }
}

// Protocol values may be embedded JSON or JSON inside a quoted string.
// Leave unrelated properties in the original payload without expanding them.
fn unpack(value: &RawValue) -> Option<Cow<'_, str>> {
    let raw = value.get();
    if raw.starts_with('"') {
        #[derive(Deserialize)]
        struct Text<'a>(#[serde(borrow)] Cow<'a, str>);
        serde_json::from_str::<Text<'_>>(raw).ok().map(|s| s.0)
    } else {
        Some(Cow::Borrowed(raw))
    }
}

impl Snapshot {
    fn accept(&mut self, payload: &str, field: &str) {
        if self.incomplete {
            return;
        }
        self.bytes = self.bytes.saturating_add(payload.len());
        if payload.len() > MAX_EVENT || self.bytes > MAX_SNAPSHOT {
            self.incomplete = true;
            return;
        }
        let Ok((id, items)) = batch::parse(payload, field, 128) else {
            self.incomplete = true;
            return;
        };
        // Never evict an older player to make a replay look unambiguous.
        let index = if let Some(index) = self
            .players
            .iter()
            .position(|(key, _)| key.as_ref() == id.as_ref())
        {
            index
        } else if self.players.len() < MAX_PLAYERS {
            if self.players.is_empty() {
                self.players.reserve_exact(1);
            }
            self.players
                .push((id.into_owned().into_boxed_str(), Player::default()));
            self.players.len() - 1
        } else {
            self.incomplete = true;
            return;
        };
        let player = &mut self.players[index].1;
        self.incomplete = batch::visit(items, |record| {
            if player.playback == Playback::Destroyed {
                return Ok(());
            }
            if record.len() > MAX_RECORD {
                return Err(());
            }
            if !record.starts_with('{') {
                return Err(());
            }
            if field == "events" {
                #[derive(Deserialize)]
                struct Event<'a> {
                    #[serde(borrow)]
                    value: &'a RawValue,
                }
                let item: Event<'_> = serde_json::from_str(record).map_err(|_| ())?;
                player.event(item.value);
            } else if player.changed {
                // Keep following lifecycle events, but never repopulate
                // evidence for an ambiguous configuration in this replay.
                return Ok(());
            } else if field == "properties" {
                #[derive(Deserialize)]
                struct Property<'a> {
                    #[serde(borrow)]
                    name: Cow<'a, str>,
                    #[serde(borrow)]
                    value: Option<&'a RawValue>,
                }
                let item: Property<'_> = serde_json::from_str(record).map_err(|_| ())?;
                player.property(&item.name, item.value);
            } else {
                #[derive(Deserialize)]
                struct Message<'a> {
                    #[serde(borrow)]
                    message: Cow<'a, str>,
                }
                let item: Message<'_> = serde_json::from_str(record).map_err(|_| ())?;
                player.message(item.message.trim());
            }
            // Properties and messages arrive in different batches. A video
            // marker on either side of empty tracks is unsafe to carry over.
            player.changed |= player.no_video
                && (player.decoder.is_some()
                    || player.selection.is_some()
                    || player.platform.is_some()
                    || !player.markers.is_empty()
                    || player.unidentified_format);
            if player.changed || player.playback == Playback::Destroyed {
                player.decoder = None;
                player.selection = None;
                player.platform = None;
                player.tracks = Tracks::default();
                player.markers = Labels::default();
                player.unidentified_format = false;
                player.no_video = false;
            }
            Ok(())
        })
        .is_err();
    }

    fn describe(&self) -> String {
        if self.incomplete || self.players.is_empty() {
            return "Decoder unavailable. WebView2 supplied no complete media snapshot.".into();
        }
        // Do not guess based on event order, dimensions, or the decoder name.
        // An unknown second player could be the video the user is watching.
        let multiple = self.players.len() > 1;
        let players = self.players.iter().map(|(_, player)| player);
        let mut candidates = players.clone().filter(|player| {
            !player.no_video
                && match player.playback {
                    Playback::Suspended | Playback::Ended | Playback::Destroyed => false,
                    Playback::Paused => !multiple,
                    Playback::Play | Playback::Unknown => true,
                }
        });
        let Some(player) = candidates.next() else {
            return "Decoder unavailable. No active video player was identified.".into();
        };
        if multiple
            && (player.playback != Playback::Play
                || candidates.next().is_some()
                || (player.decoder.is_none() && player.tracks.codecs.is_empty()))
        {
            // Keep these totals separate from the per-video fields. The
            // page's selected DOM video has no matching Media player ID.
            let mut playing = PlayerTotals::default();
            let mut uncertain = PlayerTotals::default();
            for candidate in players.filter(|p| !p.no_video) {
                match candidate.playback {
                    Playback::Play => playing.add(candidate),
                    Playback::Unknown => uncertain.add(candidate),
                    Playback::Paused
                    | Playback::Suspended
                    | Playback::Ended
                    | Playback::Destroyed => {}
                }
            }
            let mut text = String::from(
                "Selected video decoder unavailable. WebView2 reported multiple media players.\nPage totals by player",
            );
            playing.append(&mut text, "Play reported");
            uncertain.append(&mut text, "Playback state unknown");
            text.push_str(SCOPE);
            return text;
        }
        let details = player.describe();
        if multiple {
            format!(
                "Media players    One video candidate among {} players\n{details}",
                self.players.len()
            )
        } else {
            details
        }
    }
}

impl Player {
    fn retire_texture(&mut self) {
        // Properties, messages and events are replayed in separate batches.
        // Clearing only previously received markers would let delayed old
        // messages repopulate the new decoder's evidence.
        self.texture_ambiguous = true;
        self.markers = Labels::default();
        self.unidentified_format = false;
    }

    fn message(&mut self, message: &str) {
        // The property replay can contain only the final decoder, while
        // messages still include selections from before a fallback. Such
        // messages can veto attribution, never establish a hardware path.
        if let Some((name, _)) = message
            .strip_prefix("Selected ")
            .and_then(|s| s.split_once(" for video decoding"))
            .filter(|(_, suffix)| suffix.is_empty() || suffix.starts_with(", config:"))
        {
            let decoder = Decoder::parse(name);
            // A wrapper such as Mojo can coexist with a concrete decoder.
            if decoder.concrete() {
                self.changed |= self
                    .selection
                    .replace(decoder)
                    .is_some_and(|old| old != decoder)
                    || self
                        .decoder
                        .is_some_and(|old| old.concrete() && old != decoder);
            }
            return;
        }
        if self.texture_ambiguous || !message.starts_with("D3DVideoDecoder") {
            return;
        }
        let known = self.markers.record(MARKERS, message);
        if message.starts_with("D3DVideoDecoder: Selected ") {
            let formats = self
                .markers
                .iter(MARKERS)
                .filter(|&m| !matches!(m, DIRECT_TEXTURE_BINDING | TEXTURE_COPY))
                .count();
            // Unknown labels are never stored, so a second selection cannot
            // be proven to repeat the first unless both labels are known.
            if self.unidentified_format || formats > 1 || (!known && formats != 0) {
                self.retire_texture();
            } else {
                self.unidentified_format = !known;
            }
        }
    }

    fn event(&mut self, value: &RawValue) {
        // Ignore nested metadata (including source URLs) without building a
        // second JSON tree for every event in a long replay.
        #[derive(Deserialize)]
        struct Lifecycle<'a> {
            #[serde(borrow)]
            event: Option<&'a str>,
        }
        let json = unpack(value);
        let Some(parsed) = json
            .as_deref()
            .filter(|s| s.trim_start().starts_with('{'))
            .and_then(|s| serde_json::from_str::<Lifecycle<'_>>(s).ok())
        else {
            // An unreadable event could hide a load or destruction.
            self.changed = true;
            self.playback = Playback::Unknown;
            return;
        };
        // A replay can start at suspension or end. Earlier decoder messages
        // may still arrive even when the original play event was omitted.
        if matches!(parsed.event, Some("kSuspended" | "kEnded")) {
            self.retire_texture();
        }
        self.playback = match parsed.event {
            Some("kPlay") => Playback::Play,
            Some("kPause") => Playback::Paused,
            Some("kSuspended") => Playback::Suspended,
            Some("kResumed") if self.playback == Playback::Suspended => Playback::Unknown,
            Some("kEnded") => Playback::Ended,
            Some("kWebMediaPlayerDestroyed") => Playback::Destroyed,
            Some("kLoad") => {
                // History and properties can arrive in separate batches. A
                // second load makes old decoder messages unsafe to attribute.
                self.changed |= self.loaded || self.playback != Playback::Unknown;
                self.loaded = true;
                Playback::Unknown
            }
            _ => return,
        };
    }

    fn property(&mut self, name: &str, value: Option<&RawValue>) {
        match name {
            "kVideoTracks" => {
                let Some(tracks) = value
                    .and_then(unpack)
                    .and_then(|json| Tracks::parse(&json).ok())
                else {
                    self.changed = true;
                    return;
                };
                // A resolution change within a codec does not identify a
                // new decoder. A codec switch can invalidate every old tag.
                self.changed |= self.tracks_seen
                    && (self.tracks.codecs != tracks.codecs
                        || self.tracks.unidentified != tracks.unidentified);
                self.no_video = tracks.codecs.is_empty() && !tracks.unidentified;
                self.tracks_seen |= !self.no_video;
                self.tracks = tracks;
            }
            "kVideoDecoderName" => {
                let value = value.and_then(unpack);
                let decoder = Decoder::parse(value.as_deref().unwrap_or_default());
                self.changed |= self
                    .decoder
                    .replace(decoder)
                    .is_some_and(|old| old != decoder)
                    || (decoder.concrete() && self.selection.is_some_and(|old| old != decoder));
            }
            "kIsPlatformVideoDecoder" => {
                let platform = match value.and_then(unpack).as_deref() {
                    Some("true") => Platform::Yes,
                    Some("false") => Platform::No,
                    _ => Platform::Unavailable,
                };
                self.changed |= self
                    .platform
                    .replace(platform)
                    .is_some_and(|old| old != platform);
            }
            _ => {}
        }
    }

    fn decode_path(&self) -> DecodePath {
        match (self.decoder.map(Decoder::label), self.platform) {
            (Some("D3D11VideoDecoder"), Some(Platform::Yes)) => DecodePath::D3d11,
            (Some("D3D12VideoDecoder"), Some(Platform::Yes)) => DecodePath::D3d12,
            (
                Some("Dav1dVideoDecoder" | "FFmpegVideoDecoder" | "VpxVideoDecoder"),
                Some(Platform::No),
            ) => DecodePath::Software,
            _ => DecodePath::Unknown,
        }
    }

    fn track_label(&self) -> &'static str {
        // One known codec alongside an unidentified track is ambiguous.
        if self.tracks.unidentified {
            "unknown"
        } else {
            reported_label(self.tracks.codecs.iter(CODECS))
        }
    }

    fn format_label(&self) -> &'static str {
        if self.unidentified_format {
            return "unknown";
        }
        reported_label(
            self.markers
                .iter(MARKERS)
                .filter(|&marker| !matches!(marker, DIRECT_TEXTURE_BINDING | TEXTURE_COPY)),
        )
    }

    fn texture_path(&self) -> TexturePath {
        // A pixel format alone cannot establish whether a copy occurred.
        // A replay can contain both modes without identifying the latest.
        if !matches!(self.decode_path(), DecodePath::D3d11 | DecodePath::D3d12) {
            return TexturePath::Unknown;
        }
        match (
            self.markers
                .iter(MARKERS)
                .any(|m| m == DIRECT_TEXTURE_BINDING),
            self.markers.iter(MARKERS).any(|m| m == TEXTURE_COPY),
        ) {
            (true, false) => TexturePath::Binding,
            (false, true) => TexturePath::Copy,
            (true, true) => TexturePath::Both,
            (false, false) => TexturePath::Unknown,
        }
    }

    fn describe(&self) -> String {
        if self.changed {
            return "Decoder unavailable. The source, codec or decoder configuration changed during inspection. Check again after playback settles."
                .into();
        }
        let path = self.decode_path();
        let decode = match path {
            DecodePath::D3d11 => "D3D11 hardware decoding",
            DecodePath::D3d12 => "D3D12 hardware decoding",
            DecodePath::Software => "Software decoding",
            DecodePath::Unknown => "Unknown",
        };
        let d3d = matches!(path, DecodePath::D3d11 | DecodePath::D3d12);
        let texture = self.texture_path();
        let texture_path = match texture {
            TexturePath::Binding => "GPU texture reuse observed",
            TexturePath::Copy => "GPU texture copy observed",
            TexturePath::Both => {
                "Both GPU texture reuse and copying observed. Current mode unknown."
            }
            TexturePath::Unknown => "Unknown",
        };
        let mut text = format!(
            "Decode path    {decode}\nVideo decoder    {}\nPlatform decoder    {}\nDecoder texture path    {texture_path}",
            self.decoder.map_or("Unavailable", Decoder::label),
            match self.platform {
                Some(Platform::Yes) => "Yes",
                Some(Platform::No) => "No",
                _ => "Unavailable",
            },
        );
        if d3d && self.texture_ambiguous {
            text.push_str("\nTexture report    Playback or output format changed. Current binding is unknown.");
        }
        for (name, labels, dictionary) in [
            ("Video track codecs", Some(self.tracks.codecs), CODECS),
            ("Decoder output", d3d.then_some(self.markers), MARKERS),
        ] {
            if let Some(labels) = labels.filter(|labels| !labels.is_empty()) {
                let _ = write!(text, "\n{name}    ");
                for (index, label) in labels.iter(dictionary).enumerate() {
                    if index != 0 {
                        text.push_str(", ");
                    }
                    text.push_str(label);
                }
            }
        }
        if matches!(texture, TexturePath::Binding | TexturePath::Copy) {
            match (self.track_label(), self.format_label()) {
                ("unknown" | "multiple", _) | (_, "unknown" | "multiple") => {
                    text.push_str(
                        "\nTexture report    Cannot isolate a single codec and output format.",
                    );
                }
                (codec, format) => {
                    let _ = write!(
                        text,
                        "\nSame player reported    {codec} track / {format} output"
                    );
                    if let Some(size) = self.tracks.size {
                        if let Some(bytes) = size.packed_bytes(format) {
                            let _ = write!(
                                text,
                                "\nOne packed {format} picture    {}×{} · {:.2} MiB before padding\nAllocation size and copy traffic are unmeasured.",
                                size.width,
                                size.height,
                                bytes as f64 / 1_048_576.0
                            );
                        }
                    }
                }
            }
        }
        if matches!(path, DecodePath::Software) {
            text.push_str(
                "\n\nIf playback stutters, try lowering the video quality in the player.",
            );
        }
        text.push_str(SCOPE);
        text
    }
}

// Media.disable affects the entire view. Reserve at most one slot per view
// and reject excess work before copying the URL or subscribing to the replay.
// No COM call or user callback runs under this lock.
static ACTIVE: Mutex<[Option<usize>; MAX_INSPECTIONS]> = Mutex::new([None; MAX_INSPECTIONS]);
struct Request(usize);

impl Request {
    fn reserve(id: usize) -> Option<Self> {
        let mut slots = ACTIVE.lock().unwrap_or_else(|err| err.into_inner());
        if slots.contains(&Some(id)) {
            return None;
        }
        let slot = slots.iter().position(Option::is_none)?;
        slots[slot] = Some(id);
        Some(Self(slot))
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap_or_else(|err| err.into_inner())[self.0] = None;
    }
}

struct Subscription {
    receiver: ICoreWebView2DevToolsProtocolEventReceiver,
    token: i64,
}

// A flattened session is local to this WebView and this inspection. Detach
// even if subscribing or calling Media.enable fails synchronously.
struct FrameSession {
    view: ICoreWebView2_11,
    id: HSTRING,
    document: crate::player_frame::Inspection,
}

impl Drop for FrameSession {
    fn drop(&mut self) {
        let params =
            HSTRING::from(serde_json::json!({"sessionId": self.id.to_string_lossy()}).to_string());
        let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
        let _ = unsafe {
            self.view
                .CallDevToolsProtocolMethod(w!("Target.detachFromTarget"), &params, &done)
        };
    }
}

fn media_call(
    core: &ICoreWebView2,
    session: Option<&FrameSession>,
    method: PCWSTR,
    handler: &ICoreWebView2CallDevToolsProtocolMethodCompletedHandler,
) -> Result<()> {
    unsafe {
        if let Some(session) = session {
            session.view.CallDevToolsProtocolMethodForSession(
                &session.id,
                method,
                w!("{}"),
                handler,
            )
        } else {
            core.CallDevToolsProtocolMethod(method, w!("{}"), handler)
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = unsafe {
            self.receiver
                .remove_DevToolsProtocolEventReceived(self.token)
        };
    }
}

fn subscribe(
    core: &ICoreWebView2,
    event: PCWSTR,
    field: &'static str,
    state: &Rc<RefCell<Snapshot>>,
    session: Option<&FrameSession>,
) -> Result<Subscription> {
    let receiver = unsafe { core.GetDevToolsProtocolEventReceiver(event)? };
    let weak = Rc::downgrade(state);
    let expected = session.map(|session| session.id.clone());
    let callback = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
        let Some(state) = weak.upgrade() else {
            return Ok(());
        };
        if state.borrow().incomplete {
            return Ok(());
        }
        // Never merge sessions even when their player IDs are identical.
        if let Some(info) = args.as_ref().and_then(|a| {
            a.cast::<ICoreWebView2DevToolsProtocolEventReceivedEventArgs2>()
                .ok()
        }) {
            let mut raw = PWSTR::null();
            let read = unsafe { info.SessionId(&mut raw) };
            let _owner = CoTaskMemPWSTR::from(raw);
            if read.is_err() {
                state.borrow_mut().incomplete = true;
                return Ok(());
            }
            let id = if raw.is_null() {
                &[][..]
            } else {
                unsafe { raw.as_wide() }
            };
            if expected.as_deref().unwrap_or_default() != id {
                return Ok(());
            }
        } else if expected.is_some() {
            state.borrow_mut().incomplete = true;
            return Ok(());
        }
        let remaining = MAX_SNAPSHOT.saturating_sub(state.borrow().bytes);
        let json = batch::read(args, remaining);
        let mut snapshot = state.borrow_mut();
        if let Some(payload) = json {
            snapshot.accept(&payload, field);
        } else {
            snapshot.incomplete = true;
        }
        if snapshot.incomplete {
            snapshot.players.clear();
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { receiver.add_DevToolsProtocolEventReceived(&callback, &mut token)? };
    Ok(Subscription { receiver, token })
}

fn source_key(units: &[u16]) -> Result<Box<[u16]>> {
    // Never compare a truncated prefix when checking for navigation.
    if units.is_empty() || units.len() > MAX_SOURCE_UNITS {
        return Err(E_FAIL.into());
    }
    Ok(units.into())
}

fn with_source<T>(core: &ICoreWebView2, read: impl FnOnce(&[u16]) -> Result<T>) -> Result<T> {
    let mut raw = PWSTR::null();
    let result = unsafe { core.Source(&mut raw) };
    let _owner = CoTaskMemPWSTR::from(raw);
    result?;
    if raw.is_null() {
        return Err(E_FAIL.into());
    }
    // SAFETY: Source returns a terminated COM allocation owned until return.
    read(unsafe { raw.as_wide() })
}

/// Dispatch on the WebView2 STA. A synchronous failure returns Err without
/// invoking cb. After dispatch, deliver a snapshot or an unavailability reason.
pub fn inspect(core: &ICoreWebView2, cb: impl FnOnce(String) + 'static) -> Result<()> {
    let request = Request::reserve(core.as_raw() as usize)
        .ok_or_else(|| Error::new(E_FAIL, "Decoder information is already loading."))?;
    let before = with_source(core, source_key)?;
    let Some(document) = crate::player_frame::Inspection::begin(core)? else {
        return replay(core, request, before, None, cb);
    };
    let view = core.cast::<ICoreWebView2_11>()?;
    let pending = Rc::new(Cell::new(Some(cb)));
    let finish = move |reply| {
        if let Some(cb) = pending.take() {
            cb(reply);
        }
    };
    let unavailable = finish.clone();
    let failed = move || {
        unavailable("Decoder unavailable. WebView2 did not expose a separate player frame.".into())
    };
    // The local document has exactly one iframe in its body. Read only the
    // shell, never enumerate browser targets or pierce the provider document.
    let owner =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
            // DOM.getDocument enables DOM notifications as a side effect.
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            let stopped =
                unsafe { view.CallDevToolsProtocolMethod(w!("DOM.disable"), w!("{}"), &done) };
            let Some(target) = status
                .ok()
                .and_then(|_| stopped.ok())
                .and_then(|_| document.embed())
                .and_then(|embed| frame_target(&body, &embed))
            else {
                failed();
                return Ok(());
            };
            let params = HSTRING::from(format!(r#"{{"targetId":"{target}","flatten":true}}"#));
            let active = view.clone();
            let rejected = failed.clone();
            let attached = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                move |status, body| {
                    #[derive(Deserialize)]
                    struct Attached<'a> {
                        #[serde(rename = "sessionId")]
                        id: &'a str,
                    }
                    let Some(reply) = status
                        .ok()
                        .filter(|_| body.len() <= 1024)
                        .and_then(|_| serde_json::from_str::<Attached<'_>>(&body).ok())
                        .filter(|s| !s.id.is_empty() && !s.id.contains('\0'))
                    else {
                        rejected();
                        return Ok(());
                    };
                    let session = Rc::new(FrameSession {
                        view: active.clone(),
                        id: HSTRING::from(reply.id),
                        document,
                    });
                    if !session.document.current()
                        || replay(&active, request, before, Some(session), finish).is_err()
                    {
                        rejected();
                    }
                    Ok(())
                },
            ));
            if unsafe {
                view.CallDevToolsProtocolMethod(w!("Target.attachToTarget"), &params, &attached)
            }
            .is_err()
            {
                failed();
            }
            Ok(())
        }));
    unsafe {
        core.CallDevToolsProtocolMethod(
            w!("DOM.getDocument"),
            w!(r#"{"depth":3,"pierce":false}"#),
            &owner,
        )
    }
}

fn frame_target(body: &str, embed: &str) -> Option<String> {
    if body.len() > 16 * 1024 {
        return None;
    }
    #[derive(Deserialize)]
    struct Tree<'a> {
        #[serde(borrow)]
        root: Node<'a>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Node<'a> {
        node_name: &'a str,
        #[serde(borrow)]
        children: Option<&'a RawValue>,
        #[serde(borrow)]
        attributes: Option<&'a RawValue>,
        frame_id: Option<&'a str>,
    }
    let mut node = serde_json::from_str::<Tree<'_>>(body).ok()?.root;
    for name in ["HTML", "BODY", "IFRAME"] {
        let children: Vec<Node<'_>> = serde_json::from_str(node.children?.get()).ok()?;
        let mut matches = children.into_iter().filter(|n| n.node_name == name);
        node = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
    }
    let attrs: Vec<Cow<'_, str>> = serde_json::from_str(node.attributes?.get()).ok()?;
    let (pairs, []) = attrs.as_chunks::<2>() else {
        return None;
    };
    let has = |name: &str, value: &str| pairs.iter().any(|a| a[0] == name && a[1] == value);
    let id = node.frame_id?;
    (has("name", "astra-player")
        && has("src", embed)
        && !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_hexdigit()))
    .then(|| id.to_owned())
}

fn replay(
    core: &ICoreWebView2,
    request: Request,
    before: Box<[u16]>,
    session: Option<Rc<FrameSession>>,
    cb: impl FnOnce(String) + 'static,
) -> Result<()> {
    let state = Rc::new(RefCell::new(Snapshot::default()));
    // The initial Media replay precedes the enable reply.
    let listeners = Rc::new(Cell::new(Some([
        subscribe(
            core,
            w!("Media.playerPropertiesChanged"),
            "properties",
            &state,
            session.as_deref(),
        )?,
        subscribe(
            core,
            w!("Media.playerMessagesLogged"),
            "messages",
            &state,
            session.as_deref(),
        )?,
        subscribe(
            core,
            w!("Media.playerEventsAdded"),
            "events",
            &state,
            session.as_deref(),
        )?,
    ])));
    let subscriptions = listeners.clone();
    let view = core.clone();
    let scoped = session.clone();
    let enabled = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
        drop(subscriptions.take());
        let reply = if status.is_ok() {
            state.borrow().describe()
        } else {
            "Decoder unavailable. WebView2 could not start media inspection.".into()
        };
        drop(state);
        let active = view.clone();
        let guard = scoped.clone();
        let finish = Rc::new(Cell::new(Some(move |disabled: bool| {
            let current = guard.as_ref().is_none_or(|s| s.document.current());
            drop(guard);
            drop(request);
            if !disabled {
                cb(
                    "Decoder unavailable. WebView2 could not confirm that monitoring stopped."
                        .into(),
                );
            } else if !current
                || !with_source(&active, |url| Ok(url == before.as_ref())).unwrap_or(false)
            {
                cb("Decoder unavailable. The page changed during inspection.".into());
            } else {
                cb(reply);
            }
        })));
        let complete = finish.clone();
        let disabled =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, _| {
                if let Some(done) = complete.take() {
                    done(status.is_ok());
                }
                Ok(())
            }));
        if media_call(&view, scoped.as_deref(), w!("Media.disable"), &disabled).is_err() {
            if let Some(done) = finish.take() {
                done(false);
            }
        }
        Ok(())
    }));
    let started = media_call(core, session.as_deref(), w!("Media.enable"), &enabled);
    if started.is_err() {
        drop(listeners.take());
    }
    started
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn concurrent_replays_have_fixed_slots_and_release_them_on_drop() {
        let mut requests: Vec<_> = (1..=MAX_INSPECTIONS)
            .map(|id| Request::reserve(id).unwrap())
            .collect();
        let extra = MAX_INSPECTIONS + 1;
        assert!(Request::reserve(extra).is_none());
        drop(requests.remove(0));
        assert!(Request::reserve(2).is_none());
        let replacement = Request::reserve(extra).unwrap();
        assert!(Request::reserve(1).is_none());
        drop(replacement);
        assert!(Request::reserve(1).is_some());
    }

    #[test]
    fn navigation_keys_preserve_the_whole_source_or_reject_it() {
        assert!(source_key(&[]).is_err());
        let mut url = vec![b'x' as u16; MAX_SOURCE_UNITS];
        let before = source_key(&url).unwrap();
        assert_eq!(before.as_ref(), url.as_slice());
        url.push(b'y' as u16);
        assert!(source_key(&url).is_err());
    }

    #[test]
    fn cumulative_replay_budget_invalidates_previous_evidence() {
        let mut state = Snapshot::default();
        properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
        let event = r#"{"playerId":"a","messages":[]}"#;
        while state.bytes < MAX_SNAPSHOT {
            let size = (MAX_SNAPSHOT - state.bytes).min(MAX_EVENT);
            state.accept(
                &[event, &" ".repeat(size - event.len())].concat(),
                "messages",
            );
        }
        assert_eq!(state.bytes, MAX_SNAPSHOT);
        assert!(state.describe().contains("D3D11"));
        state.accept(event, "messages");
        assert!(state.describe().contains("unavailable"));
        assert!(!state.describe().contains("D3D11"));
    }

    fn properties(state: &mut Snapshot, player: &str, decoder: &str, platform: Value) {
        let event = json!({
            "playerId": player,
            "properties": [
                {"name":"kVideoDecoderName","value":decoder},
                {"name":"kIsPlatformVideoDecoder","value":platform},
                {"name":"kFrameUrl","value":"https://private.invalid/path"},
                {"name":"kVideoTracks","value":r#"[{"codec":"h264"},{"codec":"vp9"},{"codec":"h264"}]"#}
            ]
        });
        state.accept(&event.to_string(), "properties");
    }

    fn lifecycle(state: &mut Snapshot, id: &str, event: &str) {
        let payload = json!({
            "playerId":id,
            "events":[
                {"value":json!({"event":event, "url":"https://private.invalid"}).to_string()},
                {"value":r#"{"pipeline_state":"kPlaying"}"#}
            ]
        });
        state.accept(&payload.to_string(), "events");
    }

    #[test]
    fn ambiguous_players_count_distinct_paths_without_naming_the_selected_decoder() {
        let mut state = Snapshot::default();
        for id in ["direct", "copy", "mixed", "missing", "paused", "uncertain"] {
            properties(&mut state, id, "D3D11VideoDecoder", json!(true));
            if id != "uncertain" {
                lifecycle(
                    &mut state,
                    id,
                    if id == "paused" { "kPause" } else { "kPlay" },
                );
            }
        }
        properties(&mut state, "soft", "Dav1dVideoDecoder", json!(false));
        lifecycle(&mut state, "soft", "kPlay");
        for id in ["direct", "mixed", "direct", "soft", "paused", "uncertain"] {
            let event = json!({
                "playerId": id,
                "messages": [{"message":"D3DVideoDecoder is binding textures"}]
            });
            state.accept(&event.to_string(), "messages");
        }
        for id in ["copy", "mixed", "unidentified"] {
            let event = json!({
                "playerId": id,
                "messages": [{"message":"D3DVideoDecoder is copying textures"}]
            });
            state.accept(&event.to_string(), "messages");
        }
        let text = state.describe();
        assert!(text.contains("Play reported (5)    4 D3D, 1 software, 0 unknown"));
        assert!(text.contains("1 direct binding only, 1 copy only, 1 both, 1 unknown"));
        assert!(text.contains("Playback state unknown (2)    1 D3D, 0 software, 1 unknown"));
        assert!(text.contains("1 direct binding only, 0 copy only, 0 both, 0 unknown"));
        assert!(!text.contains("Video decoder    "));
        assert!(!text.contains("Decoder texture path    "));
        assert!(!text.contains("D3D11"));
        assert!(!text.contains("private"));
        assert!(text.contains("end-to-end zero-copy are unmeasured"));
    }

    #[test]
    fn stale_markers_cannot_reappear_in_page_totals() {
        let mut state = Snapshot::default();
        lifecycle(&mut state, "other", "kPlay");
        for id in ["missing-event", "empty-tracks", "reloaded"] {
            let marker = json!({
                "playerId": id,
                "messages": [{"message":"D3DVideoDecoder is binding textures"}]
            });
            state.accept(&marker.to_string(), "messages");
        }
        state.accept(
            r#"{"playerId":"missing-event","events":[{"value":"{"}]}"#,
            "events",
        );
        state.accept(
            r#"{"playerId":"empty-tracks","properties":[{"name":"kVideoTracks","value":[]}]}"#,
            "properties",
        );
        lifecycle(&mut state, "reloaded", "kLoad");
        lifecycle(&mut state, "reloaded", "kLoad");
        for id in ["missing-event", "empty-tracks", "reloaded"] {
            properties(&mut state, id, "D3D11VideoDecoder", json!(true));
            lifecycle(&mut state, id, "kPlay");
        }
        let text = state.describe();
        assert!(text.contains("Play reported (4)    0 D3D, 0 software, 4 unknown"));
        assert!(!text.contains("direct binding"));
    }

    #[test]
    fn inactive_previews_cannot_supply_the_streams_texture_or_decoder() {
        for inactive in ["kPause", "kEnded", "kWebMediaPlayerDestroyed"] {
            let mut state = Snapshot::default();
            properties(&mut state, "preview", "D3D12VideoDecoder", json!(true));
            state.accept(
                r#"{"playerId":"preview","messages":[{"message":"D3DVideoDecoder is binding textures"}]}"#,
                "messages",
            );
            lifecycle(&mut state, "preview", "kPlay");
            lifecycle(&mut state, "private-stream", "kPlay");
            properties(
                &mut state,
                "private-stream",
                "D3D11VideoDecoder",
                json!(true),
            );
            assert!(state.describe().contains("multiple media players"));
            lifecycle(&mut state, "preview", inactive);
            let text = state.describe();
            assert!(text.contains("D3D11 hardware decoding"));
            assert!(text.contains("Decoder texture path    Unknown"));
            for excluded in ["D3D12", "private", "preview", "texture binding"] {
                assert!(!text.contains(excluded));
            }
        }
    }

    #[test]
    fn require_play_evidence_and_exclude_explicitly_empty_video_tracks() {
        let mut state = Snapshot::default();
        properties(&mut state, "video", "D3D11VideoDecoder", json!(true));
        lifecycle(&mut state, "audio", "kPlay");
        state.accept(
            r#"{"playerId":"audio","properties":[{"name":"kVideoTracks","value":"[]"}]}"#,
            "properties",
        );
        assert!(!state.describe().contains("D3D11"));
        lifecycle(&mut state, "video", "kPlay");
        assert!(state.describe().contains("D3D11"));
        state.accept(r#"{"playerId":"other","messages":[]}"#, "messages");
        assert!(!state.describe().contains("D3D11"));
    }

    #[test]
    fn repeated_load_or_destroy_cannot_reuse_decoder_identity() {
        let mut state = Snapshot::default();
        properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
        lifecycle(&mut state, "a", "kLoad");
        lifecycle(&mut state, "a", "kPlay");
        state.accept(
            r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder is binding textures"}]}"#,
            "messages",
        );
        assert!(state.describe().contains("GPU texture reuse observed"));
        assert!(state.describe().contains("D3D11"));
        lifecycle(&mut state, "a", "kLoad");
        assert!(state.describe().contains("changed"));
        assert!(!state.describe().contains("D3D11"));
        let (id, player) = &state.players[0];
        assert_eq!(id.as_ref(), "a");
        assert!(player.decoder.is_none());
        assert!(player.platform.is_none());
        assert!(player.markers.is_empty());
        let mut destroyed = Snapshot::default();
        lifecycle(&mut destroyed, "a", "kWebMediaPlayerDestroyed");
        properties(&mut destroyed, "a", "D3D11VideoDecoder", json!(true));
        lifecycle(&mut destroyed, "a", "kPlay");
        assert!(!destroyed.describe().contains("D3D11"));
    }

    #[test]
    fn codec_switch_invalidates_decoder_evidence_but_size_changes_do_not() {
        let mut state = Snapshot::default();
        properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
        state.accept(
            r#"{"playerId":"a","properties":[{"name":"kVideoTracks","value":[{"codec":"vp9","coded_size":"1920x1080"},{"codec":"h264"}]}]}"#,
            "properties",
        );
        assert!(state.describe().contains("D3D11"));
        state.accept(
            r#"{"playerId":"a","properties":[{"name":"kVideoTracks","value":[{"codec":"av1"}]}]}"#,
            "properties",
        );
        assert!(state.describe().contains("changed"));
        assert!(!state.describe().contains("D3D11"));
    }

    #[test]
    fn packed_picture_requires_an_unambiguous_d3d_report_and_follows_size_changes() {
        let mut state = Snapshot::default();
        state.accept(
            r#"{"playerId":"a","properties":[{"name":"kVideoDecoderName","value":"D3D11VideoDecoder"},{"name":"kIsPlatformVideoDecoder","value":true},{"name":"kVideoTracks","value":[{"codec":"av1","coded size":"1920x1080"}]}]}"#,
            "properties",
        );
        state.accept(
            r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder: Selected NV12"}]}"#,
            "messages",
        );
        assert!(!state.describe().contains("MiB"));
        state.accept(
            r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder is binding textures"}]}"#,
            "messages",
        );
        assert!(state
            .describe()
            .contains("1920×1080 · 2.97 MiB before padding"));
        state.accept(
            r#"{"playerId":"a","properties":[{"name":"kVideoTracks","value":[{"codec":"av1","coded_size":"1280x720"}]}]}"#,
            "properties",
        );
        assert!(state
            .describe()
            .contains("1280×720 · 1.32 MiB before padding"));
        state.accept(
            r#"{"playerId":"a","properties":[{"name":"kVideoTracks","value":[{"codec":"av1","coded size":"1920x1080"},{"codec":"av1","coded size":"1280x720"}]}]}"#,
            "properties",
        );
        assert!(state.describe().contains("direct texture binding"));
        assert!(!state.describe().contains("MiB"));
    }

    #[test]
    fn packed_bytes_reject_unknown_formats_and_invalid_planar_sizes() {
        let size = CodedSize {
            width: 1920,
            height: 1080,
        };
        assert_eq!(size.packed_bytes("NV12"), Some(3_110_400));
        assert_eq!(size.packed_bytes("P010LE"), Some(6_220_800));
        assert_eq!(size.packed_bytes("XB30"), Some(8_294_400));
        assert_eq!(size.packed_bytes("unknown"), None);
        assert_eq!(
            CodedSize {
                width: 1919,
                ..size
            }
            .packed_bytes("NV12"),
            None
        );
    }

    #[test]
    fn player_limit_cannot_evict_competing_evidence() {
        let mut state = Snapshot::default();
        properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
        lifecycle(&mut state, "a", "kPlay");
        for i in 1..MAX_PLAYERS {
            lifecycle(&mut state, &i.to_string(), "kEnded");
        }
        lifecycle(&mut state, "a", "kPlay");
        assert!(state.describe().contains("D3D11"));
        lifecycle(&mut state, "overflow", "kPlay");
        assert_eq!(state.players.len(), MAX_PLAYERS);
        assert!(state.describe().contains("unavailable"));
        assert!(!state.describe().contains("D3D11"));
    }

    #[test]
    fn replay_keeps_only_fixed_labels_regardless_of_order() {
        let mut state = Snapshot::default();
        state.accept(
            &json!({
                "playerId":"private-id",
                "messages":[
                    {"message":"D3DVideoDecoder is binding textures"},
                    {"message":" D3DVideoDecoder: Selected NV12 "},
                    {"message":"D3DVideoDecoder: Selected NV12"},
                    {"message":"unrelated P010LE https://private.invalid"},
                    {"message":"private-message"}
                ]
            })
            .to_string(),
            "messages",
        );
        properties(&mut state, "private-id", "D3D11VideoDecoder", json!("true"));
        properties(&mut state, "private-id", "D3D11VideoDecoder", json!(true));
        let text = state.describe();
        for label in [
            "Decode path    D3D11 hardware decoding",
            "D3D11VideoDecoder",
            "Yes",
            "H.264, VP9",
            "NV12",
            "direct texture binding",
            "Decoder texture path    GPU texture reuse observed",
        ] {
            assert!(text.contains(label));
        }
        assert!(!text.contains("private"));
        assert!(!text.contains("P010LE"));
    }

    #[test]
    fn software_and_unknown_labels_cannot_claim_hardware() {
        for name in ["Dav1dVideoDecoder", "FFmpegVideoDecoder", "VpxVideoDecoder"] {
            let mut software = Snapshot::default();
            properties(&mut software, "a", name, json!(false));
            let text = software.describe();
            assert!(text.contains(name));
            assert!(text.contains("Platform decoder    No"));
            assert!(text.contains("Decode path    Software decoding"));
            assert!(!text.contains("hardware decoding"));
        }
        let mut unknown = Snapshot::default();
        properties(
            &mut unknown,
            "b",
            "D3D11VideoDecoder private",
            json!("true private"),
        );
        let text = unknown.describe();
        assert!(text.contains("Unavailable"));
        assert!(text.contains("Decode path    Unknown"));
        assert!(!text.contains("D3D11"));
        assert!(!text.contains("private"));
        assert!(!text.contains("Yes"));
    }

    #[test]
    fn texture_messages_do_not_confirm_an_unidentified_decode_path() {
        for (name, platform) in [
            ("D3D11VideoDecoder", json!(false)),
            ("D3D12VideoDecoder", Value::Null),
            ("Dav1dVideoDecoder", json!(true)),
            ("MojoVideoDecoder", json!(true)),
        ] {
            let mut state = Snapshot::default();
            properties(&mut state, "a", name, platform);
            state.accept(
                r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder is binding textures"}]}"#,
                "messages",
            );
            let text = state.describe();
            assert!(text.contains("Decode path    Unknown"));
            assert!(text.contains("Decoder texture path    Unknown"));
            assert!(!text.contains("direct texture binding"));
        }
    }

    #[test]
    fn d3d12_texture_path_requires_an_unambiguous_runtime_message() {
        let mut state = Snapshot::default();
        properties(&mut state, "a", "D3D12VideoDecoder", json!(true));
        state.accept(
            r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder: Selected P010LE"}]}"#,
            "messages",
        );
        let text = state.describe();
        assert!(text.contains("Decode path    D3D12 hardware decoding"));
        assert!(text.contains("Decoder texture path    Unknown"));
        assert!(text.contains("Decoder output    P010LE"));

        state.accept(
            r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder is copying textures"}]}"#,
            "messages",
        );
        assert!(state.describe().contains("GPU texture copy observed"));

        state.accept(
            r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder is binding textures"}]}"#,
            "messages",
        );
        let text = state.describe();
        assert!(text.contains("Both GPU texture reuse and copying observed"));
        assert!(text.contains("end-to-end zero-copy are unmeasured"));
    }

    #[test]
    fn distinct_players_and_decoder_switches_are_inconclusive() {
        let mut different = Snapshot::default();
        properties(&mut different, "a", "D3D11VideoDecoder", json!(true));
        different.accept(r#"{"playerId":"b","messages":[]}"#, "messages");
        assert!(different.describe().contains("multiple media players"));
        for (name, platform) in [("VpxVideoDecoder", true), ("D3D11VideoDecoder", false)] {
            let mut changed = Snapshot::default();
            properties(&mut changed, "a", "D3D11VideoDecoder", json!(true));
            properties(&mut changed, "a", name, json!(platform));
            properties(&mut changed, "a", "D3D11VideoDecoder", json!(true));
            assert!(changed.describe().contains("changed"));
            assert!(!changed.describe().contains("D3D11"));
        }
    }

    #[test]
    fn replayed_decoder_selection_vetoes_a_stale_binding_in_either_batch_order() {
        let messages = r#"{"playerId":"a","messages":[
            {"message":"D3DVideoDecoder is binding textures"},
            {"message":"Selected Dav1dVideoDecoder for video decoding, config: private"}
        ]}"#;
        for first in [true, false] {
            let mut state = Snapshot::default();
            if first {
                state.accept(messages, "messages");
            }
            properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
            if !first {
                state.accept(messages, "messages");
            }
            let text = state.describe();
            assert!(text.contains("changed"));
            assert!(!text.contains("D3D11"));
            assert!(!text.contains("private"));
            assert!(!text.contains("GPU texture reuse"));
        }
    }

    #[test]
    fn selection_only_vetoes_and_never_promotes_a_wrapper_to_hardware() {
        let mut state = Snapshot::default();
        state.accept(
            r#"{"playerId":"a","messages":[
            {"message":"Selected MojoVideoDecoder for video decoding"},
            {"message":"Selected D3D11VideoDecoder for video decoding"},
            {"message":"D3DVideoDecoder is binding textures"}
        ]}"#,
            "messages",
        );
        assert!(!state.describe().contains("texture reuse"));
        properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
        assert!(state.describe().contains("GPU texture reuse observed"));
        state.accept(
            r#"{"playerId":"a","messages":[
            {"message":"Selected D3D12VideoDecoder for video decoding"}
        ]}"#,
            "messages",
        );
        assert!(state.describe().contains("changed"));
    }

    #[test]
    fn unknown_format_transitions_retire_old_and_delayed_binding_in_both_orders() {
        let unknown = "P010LE https://private.invalid";
        for (first, second) in [("NV12", unknown), (unknown, "NV12"), (unknown, "other")] {
            let mut state = Snapshot::default();
            properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
            for message in [
                format!("D3DVideoDecoder: Selected {first}"),
                "D3DVideoDecoder is binding textures".into(),
                format!("D3DVideoDecoder: Selected {second}"),
                "D3DVideoDecoder is binding textures".into(),
            ] {
                state.accept(
                    &json!({"playerId":"a","messages":[{"message":message}]}).to_string(),
                    "messages",
                );
            }
            let text = state.describe();
            assert!(text.contains("D3D11 hardware decoding"));
            assert!(text.contains("Decoder texture path    Unknown"));
            assert!(!text.contains("texture reuse"));
            assert!(!text.contains("direct texture binding"));
            assert!(!text.contains("private"));
            lifecycle(&mut state, "a", "kPlay");
            lifecycle(&mut state, "other", "kPlay");
            assert!(state
                .describe()
                .contains("0 direct binding only, 0 copy only, 0 both, 1 unknown"));
        }
    }

    #[test]
    fn first_event_can_retire_texture_evidence_without_a_prior_play_or_pause() {
        let binding =
            r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder is binding textures"}]}"#;
        for boundary in ["kSuspended", "kEnded"] {
            for delayed in [false, true] {
                let mut state = Snapshot::default();
                properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
                if !delayed {
                    state.accept(binding, "messages");
                }
                lifecycle(&mut state, "a", boundary);
                if boundary == "kSuspended" {
                    lifecycle(&mut state, "a", "kResumed");
                }
                lifecycle(&mut state, "a", "kPlay");
                if delayed {
                    state.accept(binding, "messages");
                }
                let text = state.describe();
                assert!(text.contains("D3D11 hardware decoding"));
                assert!(text.contains("Decoder texture path    Unknown"));
                assert!(!text.contains("texture reuse"));
                assert!(!text.contains("direct texture binding"));
                lifecycle(&mut state, "other", "kPlay");
                assert!(state
                    .describe()
                    .contains("0 direct binding only, 0 copy only, 0 both, 1 unknown"));
            }
        }
    }

    #[test]
    fn late_texture_batches_cannot_cross_playback_or_format_boundaries() {
        for boundary in ["kEnded", "kSuspended", "kLoad", "format"] {
            let mut state = Snapshot::default();
            properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
            lifecycle(&mut state, "a", "kPlay");
            if boundary == "format" {
                state.accept(
                    r#"{"playerId":"a","messages":[
                    {"message":"D3DVideoDecoder: Selected NV12"},
                    {"message":"D3DVideoDecoder: Selected P010LE"}
                ]}"#,
                    "messages",
                );
            } else {
                lifecycle(&mut state, "a", boundary);
                lifecycle(&mut state, "a", "kPlay");
            }
            state.accept(r#"{"playerId":"a","messages":[{"message":"D3DVideoDecoder is binding textures"}]}"#, "messages");
            assert!(!state.describe().contains("texture reuse"));
            lifecycle(&mut state, "other", "kPlay");
            let text = state.describe();
            assert!(!text.contains("1 direct binding only"));
            assert!(!text.contains("direct texture binding"));
        }
    }

    #[test]
    fn malformed_or_oversized_snapshots_cannot_reuse_partial_evidence() {
        assert!(Snapshot::default().describe().contains("unavailable"));
        for invalid in ["not JSON", "{}", &"x".repeat(MAX_EVENT + 1)] {
            let mut state = Snapshot::default();
            properties(&mut state, "a", "D3D11VideoDecoder", json!(true));
            state.accept(invalid, "properties");
            assert!(state.describe().contains("unavailable"));
            assert!(!state.describe().contains("D3D11"));
        }
    }

    #[test]
    fn codecs_require_explicit_recognized_video_track_fields() {
        let tracks =
            Tracks::parse(r#"[{"codec":"hevc"}, {"codec":"av1"}, {"codec":"unknown"}]"#).unwrap();
        assert!(tracks.codecs.iter(CODECS).eq(["AV1", "HEVC"]));
        assert!(tracks.unidentified);
        for value in [
            json!("av1"),
            json!({"codec":"vp9"}),
            json!([{"profile":"h264"}]),
        ] {
            if let Ok(tracks) = Tracks::parse(&value.to_string()) {
                assert!(tracks.codecs.is_empty());
            }
        }
    }
}
