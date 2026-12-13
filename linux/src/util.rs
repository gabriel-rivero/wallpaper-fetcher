// Small pure helpers shared by the providers and the Plasma backend: percent-encoding for query
// values (like .NET's Uri.EscapeDataString) and file:// URLs for Plasma.

/// Escapes a value for use in a URL query string, leaving RFC 3986 unreserved characters alone.
pub fn escape_query_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                escaped.push(byte as char)
            }
            _ => escaped.push_str(&format!("%{byte:02X}")),
        }
    }
    escaped
}

/// Builds a `file://` URL Plasma's image wallpaper plugin accepts, percent-encoding anything that
/// would otherwise be misread as URL syntax.
pub fn to_file_url(path: &std::path::Path) -> String {
    let text = path.to_string_lossy();
    let mut url = String::from("file://");
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                url.push(byte as char)
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// Escapes a string for inclusion inside a JavaScript string literal, used by the Plasma scripts.
pub fn js_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn given_a_tag_with_spaces_when_escaping_then_they_become_percent20() {
        assert_eq!(escape_query_value("cyberpunk 2077"), "cyberpunk%202077");
        assert_eq!(escape_query_value("video_game"), "video_game");
        assert_eq!(escape_query_value("a+b&c"), "a%2Bb%26c");
    }

    #[test]
    fn given_a_path_with_spaces_when_building_a_file_url_then_it_is_encoded() {
        let url = to_file_url(Path::new("/home/kai/Pictures/my wall.jpg"));

        assert_eq!(url, "file:///home/kai/Pictures/my%20wall.jpg");
    }

    #[test]
    fn given_a_string_with_quotes_when_escaping_for_js_then_it_stays_a_literal() {
        assert_eq!(js_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(js_string("line\nbreak"), "\"line\\nbreak\"");
    }
}
