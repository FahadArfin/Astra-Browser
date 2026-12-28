use super::{check_limit, Bookmark, ImportError, MAX_BOOKMARK_DEPTH, MAX_BOOKMARK_NODES};

pub(super) const INVALID_HTML: ImportError = ImportError::InvalidStructure("Edge Favorites HTML");

/// Parse the Netscape bookmark interchange format emitted by Edge.
/// Markup and favicon metadata are discarded without rendering or fetching anything.
pub(super) fn parse(mut input: &str) -> Result<Vec<Bookmark>, ImportError> {
    let header = next_tag(&mut input)?.ok_or(INVALID_HTML)?;
    if !header.is("!DOCTYPE")
        || !header
            .attributes
            .eq_ignore_ascii_case("NETSCAPE-Bookmark-file-1")
    {
        return Err(INVALID_HTML);
    }

    while let Some(tag) = next_tag(&mut input)? {
        if tag.is("DL") {
            let mut node_count = 0;
            let bookmarks = parse_list(&mut input, 1, &mut node_count)?;
            while let Some(tag) = next_tag(&mut input)? {
                if !tag.is_any(&["P", "/P", "/BODY", "/HTML"]) {
                    return Err(INVALID_HTML);
                }
            }
            return Ok(bookmarks);
        }
        if !tag.is_any(&[
            "HTML", "HEAD", "/HEAD", "META", "TITLE", "/TITLE", "H1", "/H1", "BODY",
        ]) {
            return Err(INVALID_HTML);
        }
    }
    Err(INVALID_HTML)
}

fn parse_list(
    input: &mut &str,
    depth: usize,
    node_count: &mut usize,
) -> Result<Vec<Bookmark>, ImportError> {
    let mut bookmarks: Vec<Bookmark> = Vec::new();
    let mut pending_folder = false;
    while let Some(tag) = next_tag(input)? {
        if tag.is("/DL") {
            return Ok(bookmarks);
        }
        if tag.is("DL") && pending_folder {
            let folder = bookmarks.last_mut().ok_or(INVALID_HTML)?;
            folder.children = parse_list(input, depth + 1, node_count)?;
            pending_folder = false;
            continue;
        }
        if tag.is_any(&["DT", "/DT", "DD", "/DD", "P", "/P", "HR"]) {
            continue;
        }
        if !tag.is("H3") && !tag.is("A") {
            return Err(INVALID_HTML);
        }

        *node_count += 1;
        check_limit(*node_count, MAX_BOOKMARK_NODES, "bookmarks")?;
        check_limit(depth, MAX_BOOKMARK_DEPTH, "bookmark depth")?;

        pending_folder = tag.is("H3");
        let (title, url) = if pending_folder {
            let mut title = read_label(input, "/H3")?;
            let toolbar = attribute(tag.attributes, "PERSONAL_TOOLBAR_FOLDER")
                .is_some_and(|value| value.eq_ignore_ascii_case("true"));
            if title.trim().is_empty() && toolbar {
                title = String::from("Favorites bar");
            }
            (title, None)
        } else {
            let href = attribute(tag.attributes, "HREF").ok_or(INVALID_HTML)?;
            (read_label(input, "/A")?, Some(decode_entities(href)))
        };
        bookmarks.push(Bookmark {
            title,
            url,
            children: Vec::new(),
        });
    }
    Err(INVALID_HTML)
}

struct Tag<'a> {
    name: &'a str,
    attributes: &'a str,
}

impl Tag<'_> {
    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    fn is_any(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.is(name))
    }
}

fn next_tag<'a>(input: &mut &'a str) -> Result<Option<Tag<'a>>, ImportError> {
    while let Some((_, tag)) = (*input).split_once('<') {
        if let Some(comment) = tag.strip_prefix("!--") {
            let (_, rest) = comment.split_once("-->").ok_or(INVALID_HTML)?;
            *input = rest;
            continue;
        }

        // A quoted attribute can contain '>' without closing the tag.
        let mut quote = None;
        let end = tag
            .bytes()
            .position(|byte| match quote {
                Some(delimiter) => {
                    if delimiter == byte {
                        quote = None;
                    }
                    false
                }
                None if matches!(byte, b'\'' | b'"') => {
                    quote = Some(byte);
                    false
                }
                None => byte == b'>',
            })
            .ok_or(INVALID_HTML)?;
        *input = &tag[end + 1..];
        let body = tag[..end].trim();
        let name_end = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let name = &body[..name_end];
        return Ok(Some(Tag {
            name: name.strip_suffix('/').unwrap_or(name),
            attributes: body[name_end..].trim(),
        }));
    }
    *input = "";
    Ok(None)
}

fn read_label(input: &mut &str, closing_tag: &str) -> Result<String, ImportError> {
    let text = *input;
    let label_end = text.find('<').ok_or(INVALID_HTML)?;
    *input = &text[label_end..];
    if !next_tag(input)?.is_some_and(|tag| tag.is(closing_tag)) {
        return Err(INVALID_HTML);
    }
    Ok(decode_entities(&text[..label_end]))
}

fn attribute<'a>(mut input: &'a str, expected_name: &str) -> Option<&'a str> {
    while !input.is_empty() {
        let name_end = input
            .find(|c: char| c.is_ascii_whitespace() || c == '=')
            .unwrap_or(input.len());
        let name = &input[..name_end];
        let rest = input[name_end..].trim_start();
        let Some(value) = rest.strip_prefix('=') else {
            input = rest;
            continue;
        };
        let value = value.trim_start();
        let (value, rest) = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split_once(quote)?,
            _ => value
                .split_once(|c: char| c.is_ascii_whitespace())
                .unwrap_or((value, "")),
        };
        if name.eq_ignore_ascii_case(expected_name) {
            return Some(value);
        }
        input = rest.trim_start();
    }
    None
}

fn decode_entities(mut input: &str) -> String {
    let mut decoded = String::new();
    while let Some((text, entity_start)) = input.split_once('&') {
        decoded.push_str(text);
        // Edge produces named and numeric entities for HTML-sensitive characters.
        let end = entity_start.bytes().take(16).position(|byte| byte == b';');
        if let Some(end) = end {
            if let Some(character) = entity_character(&entity_start[..end]) {
                decoded.push(character);
                input = &entity_start[end + 1..];
                continue;
            }
        }
        decoded.push('&');
        input = entity_start;
    }
    decoded.push_str(input);
    decoded
}

fn entity_character(entity: &str) -> Option<char> {
    Some(match entity {
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "nbsp" => '\u{00a0}',
        _ => {
            let number = entity.strip_prefix('#')?;
            let value = if let Some(hex) = number.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                number.parse().ok()?
            };
            char::from_u32(value).filter(|character| *character != '\0')?
        }
    })
}
