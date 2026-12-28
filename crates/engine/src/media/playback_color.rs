//! On-demand frame metadata and CSS capability signals for Playback statistics.

use serde::Deserialize;
use std::fmt::Write;

pub(super) const SCRIPT: &str = r#"
    function playbackColor(video) {
        if (!video) return null;
        function range(feature) {
            if (!matchMedia(`(${feature}: standard)`).matches) return 'unknown';
            return matchMedia(`(${feature}: high)`).matches ? 'high' : 'standard';
        }
        const result = { display_range: 'unknown', video_range: 'unknown' };
        try {
            result.display_range = range('dynamic-range');
            result.video_range = range('video-dynamic-range');
        } catch { /* The CSS capability can be unavailable in this runtime. */ }

        // Take one short-lived frame on explicit inspection. Skip EME-linked
        // videos and object-backed sources such as capture and MediaSourceHandle.
        // WebCodecs enforces origin cleanliness.
        try {
            if (document.hidden || video.mediaKeys || video.srcObject || video.seeking
                || video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA
                || typeof VideoFrame !== 'function') return result;
            const frame = new VideoFrame(video);
            try {
                const color = frame.colorSpace;
                switch (color?.transfer) {
                    case 'pq': result.transfer = 'pq'; break;
                    case 'hlg': result.transfer = 'hlg'; break;
                    case 'bt709': result.transfer = 'bt709'; break;
                    case 'smpte170m': result.transfer = 'smpte170m'; break;
                    case 'iec61966-2-1': result.transfer = 'srgb'; break;
                    case 'linear': result.transfer = 'linear'; break;
                }
                const primaries = color?.primaries;
                if (['bt709', 'bt470bg', 'smpte170m', 'bt2020', 'smpte432'].includes(primaries)) {
                    result.primaries = primaries;
                }
                const matrix = color?.matrix;
                if (['rgb', 'bt709', 'bt470bg', 'smpte170m', 'bt2020-ncl', 'bt2020-cl'].includes(matrix)) {
                    result.matrix = matrix;
                }
                const fullRange = color?.fullRange;
                if (typeof fullRange === 'boolean') result.full_range = fullRange;
                const format = frame.format;
                if (['I420', 'I420A', 'I420P10', 'I420P12', 'I420AP10', 'I420AP12',
                     'I422', 'I422A', 'I422P10', 'I422P12', 'I422AP10', 'I422AP12',
                     'I444', 'I444A', 'I444P10', 'I444P12', 'I444AP10', 'I444AP12',
                     'NV12', 'RGBA', 'RGBX', 'BGRA', 'BGRX'].includes(format)) {
                    result.format = format;
                }
            } finally {
                frame.close();
            }
        } catch { /* A protected, cross-origin, or unreadable frame can be rejected. */ }
        return result;
    }
"#;

#[derive(Deserialize)]
pub(super) struct Observation {
    display_range: Range,
    video_range: Range,
    transfer: Option<Transfer>,
    format: Option<String>,
    primaries: Option<Primaries>,
    matrix: Option<Matrix>,
    full_range: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Range {
    High,
    Standard,
    #[serde(other)]
    Unknown,
}

impl Range {
    fn label(&self) -> &'static str {
        match self {
            Self::High => "High",
            Self::Standard => "Standard",
            Self::Unknown => "Unavailable",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Transfer {
    Pq,
    Hlg,
    Bt709,
    Smpte170m,
    Srgb,
    Linear,
    #[serde(other)]
    Unknown,
}

impl Transfer {
    fn label(&self) -> &'static str {
        match self {
            Self::Pq => "PQ (HDR)",
            Self::Hlg => "HLG (HDR)",
            Self::Bt709 => "BT.709",
            Self::Smpte170m => "SMPTE 170M",
            Self::Srgb => "sRGB",
            Self::Linear => "Linear",
            Self::Unknown => "Unavailable",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Primaries {
    Bt709,
    Bt470bg,
    Smpte170m,
    Bt2020,
    Smpte432,
    #[serde(other)]
    Unknown,
}

impl Primaries {
    fn label(&self) -> Option<&'static str> {
        match self {
            Self::Bt709 => Some("BT.709"),
            Self::Bt470bg => Some("BT.470 BG"),
            Self::Smpte170m => Some("SMPTE 170M"),
            Self::Bt2020 => Some("BT.2020"),
            Self::Smpte432 => Some("Display P3"),
            Self::Unknown => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Matrix {
    Rgb,
    Bt709,
    Bt470bg,
    Smpte170m,
    Bt2020Ncl,
    Bt2020Cl,
    #[serde(other)]
    Unknown,
}

impl Matrix {
    fn label(&self) -> Option<&'static str> {
        match self {
            Self::Rgb => Some("RGB"),
            Self::Bt709 => Some("BT.709"),
            Self::Bt470bg => Some("BT.470 BG"),
            Self::Smpte170m => Some("SMPTE 170M"),
            Self::Bt2020Ncl => Some("BT.2020 non-constant"),
            Self::Bt2020Cl => Some("BT.2020 constant"),
            Self::Unknown => None,
        }
    }
}

impl Observation {
    pub(super) fn append(&self, summary: &mut String) {
        const FORMATS: &[&str] = &[
            "I420", "I420A", "I420P10", "I420P12", "I420AP10", "I420AP12", "I422", "I422A",
            "I422P10", "I422P12", "I422AP10", "I422AP12", "I444", "I444A", "I444P10", "I444P12",
            "I444AP10", "I444AP12", "NV12", "RGBA", "RGBX", "BGRA", "BGRX",
        ];
        let format = self
            .format
            .as_deref()
            .filter(|fmt| FORMATS.contains(fmt))
            .unwrap_or("Unavailable");
        let _ = write!(
            summary,
            "\nCurrent frame transfer · {} · Pixel format · {format}",
            self.transfer
                .as_ref()
                .map_or("Unavailable", Transfer::label),
        );
        let primaries = self.primaries.as_ref().and_then(Primaries::label);
        let matrix = self.matrix.as_ref().and_then(Matrix::label);
        let range = self
            .full_range
            .map(|full| if full { "Full" } else { "Limited" });
        if primaries.or(matrix).or(range).is_some() {
            let _ = write!(
                summary,
                "\nFrame color · Primaries {} · Matrix {} · Range {}",
                primaries.unwrap_or("Unavailable"),
                matrix.unwrap_or("Unavailable"),
                range.unwrap_or("Unavailable"),
            );
        }
        let _ = write!(
            summary,
            "\nWebView2 range capability · Display {} · Video {}\nHDR display output is unmeasured.",
            self.display_range.label(),
            self.video_range.label(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_and_hdr_transfer_do_not_establish_display_output() {
        let observation: Observation = serde_json::from_str(
            r#"{"display_range":"high","video_range":"unknown","transfer":"pq","format":"I420P10",
                "primaries":"bt2020","matrix":"bt2020-ncl","full_range":false}"#,
        )
        .unwrap();
        let mut summary = String::new();
        observation.append(&mut summary);
        assert!(summary.contains("Current frame transfer · PQ (HDR) · Pixel format · I420P10"));
        assert!(summary.contains(
            "Frame color · Primaries BT.2020 · Matrix BT.2020 non-constant · Range Limited"
        ));
        assert!(summary.contains("Display High · Video Unavailable"));
        assert!(summary.contains("HDR display output is unmeasured."));
    }

    #[test]
    fn unrecognized_metadata_does_not_reach_the_report() {
        let observation: Observation = serde_json::from_str(
            r#"{"display_range":"private","video_range":"standard","transfer":"private",
                "format":"private","primaries":"private","matrix":"private"}"#,
        )
        .unwrap();
        let mut summary = String::new();
        observation.append(&mut summary);
        assert!(
            summary.contains("Current frame transfer · Unavailable · Pixel format · Unavailable")
        );
        assert!(summary.contains("Display Unavailable · Video Standard"));
        assert!(!summary.contains("Frame color"));
        assert!(!summary.contains("private"));
    }
}
