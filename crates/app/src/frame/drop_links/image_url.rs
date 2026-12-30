//! Extract the URL from the single image in a Chromium native drag fragment.

use windows_sys::Win32::{
    Foundation::HGLOBAL,
    System::Memory::{GlobalLock, GlobalSize, GlobalUnlock},
};

const MAX_HTML_BYTES: usize = 64 * 1024;
const START_MARKER: &[u8] = b"<!--StartFragment-->";
const END_MARKER: &[u8] = b"<!--EndFragment-->";

pub(super) unsafe fn read_image_src(handle: HGLOBAL) -> Option<String> {
    let size = GlobalSize(handle);
    if size == 0 || size > MAX_HTML_BYTES {
        return None;
    }
    let buffer = GlobalLock(handle).cast::<u8>();
    if buffer.is_null() {
        return None;
    }
    // Keep all references to the OLE buffer within the lifetime of its lock.
    let src = fragment(std::slice::from_raw_parts(buffer, size)).and_then(image_src);
    GlobalUnlock(handle);
    src
}

fn fragment(data: &[u8]) -> Option<&str> {
    // CF_HTML records byte offsets into its UTF-8 payload.
    let data = data.split(|&byte| byte == 0).next()?;
    let header_end = data.iter().position(|&byte| byte == b'<')?;
    let header = std::str::from_utf8(&data[..header_end]).ok()?;
    let mut lines = header.split(['\r', '\n']);
    if !matches!(lines.next(), Some("Version:0.9" | "Version:1.0")) {
        return None;
    }
    let mut start = None;
    let mut end = None;
    for (field, value) in lines.filter_map(|line| line.split_once(':')) {
        let offset = match field {
            "StartFragment" => &mut start,
            "EndFragment" => &mut end,
            _ => continue,
        };
        if offset.is_some() {
            return None;
        }
        *offset = Some(value.trim_ascii().parse::<usize>().ok()?);
    }
    let (start, end) = (start?, end?);
    if !data.get(..start)?.ends_with(START_MARKER) || !data.get(end..)?.starts_with(END_MARKER) {
        return None;
    }
    std::str::from_utf8(data.get(start..end)?).ok()
}

fn image_src(markup: &str) -> Option<String> {
    let markup = markup.trim_ascii();
    if !markup.get(..4)?.eq_ignore_ascii_case("<img") {
        return None;
    }
    let mut rest = &markup[4..];
    let mut src = None;
    // Blink serializes an image drag as a single element with quoted values.
    // Requiring that exact shape avoids treating selections and link markup as images.
    loop {
        let attributes = rest.trim_ascii_start();
        if matches!(attributes, ">" | "/>") {
            return decode_src(src?);
        }
        if attributes.len() == rest.len() {
            return None;
        }
        let name_end = attributes.find(|ch: char| {
            ch.is_ascii_whitespace() || matches!(ch, '=' | '/' | '>' | '<' | '\'' | '"')
        })?;
        if name_end == 0 {
            return None;
        }
        let (name, after_name) = attributes.split_at(name_end);
        let value = after_name.trim_ascii_start().strip_prefix('=');
        rest = after_name;
        let mut attribute_value = None;
        if let Some(value) = value {
            let value = value.trim_ascii_start();
            let quote = value.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
            let (value, after_value) = value[1..].split_once(quote)?;
            attribute_value = Some(value);
            rest = after_value;
        }
        if name.eq_ignore_ascii_case("src") {
            if src.is_some() {
                return None;
            }
            src = Some(attribute_value?);
        }
    }
}

fn decode_src(src: &str) -> Option<String> {
    let mut parts = src.split('&');
    let mut decoded = parts.next()?.to_owned();
    for part in parts {
        let (entity, tail) = part.split_once(';')?;
        let ch = match entity {
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            "lt" => '<',
            "gt" => '>',
            "nbsp" => '\u{a0}',
            _ => {
                let digits = entity.strip_prefix('#')?;
                let value = match digits.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => digits.parse().ok()?,
                };
                char::from_u32(value)?
            }
        };
        decoded.push(ch);
        decoded.push_str(tail);
    }
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_native_image_fragment() {
        let markup = r#"<img alt="Café > &lt;img src='https://example.org/other'&gt;" data-src="unused" src="https://example.org/image?x=1&amp;y=2">"#;
        let prefix = "<html>©<!--StartFragment-->";
        let header = "Version:0.9\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
        let start = header.len() + prefix.len();
        let end = start + markup.len();
        let payload = format!(
            "Version:0.9\r\nStartFragment:{start:010}\r\nEndFragment:{end:010}\r\n{prefix}{markup}<!--EndFragment--></html>\0"
        );
        assert_eq!(
            fragment(payload.as_bytes()).and_then(image_src).as_deref(),
            Some("https://example.org/image?x=1&y=2")
        );
        assert!(fragment(&payload.as_bytes()[..end]).is_none());
    }

    #[test]
    fn requires_one_standalone_image_with_one_src() {
        for markup in [
            r#"<a href="https://example.org"><img src="https://example.org/image"></a>"#,
            r#"<img src="https://example.org/first"><img src="https://example.org/second">"#,
            r#"<img src="https://example.org/first" SRC="https://example.org/second">"#,
            r#"<img data-src="https://example.org/image">"#,
            r#"<img src="https://example.org/image""#,
        ] {
            assert!(image_src(markup).is_none(), "accepted {markup}");
        }
    }
}
