use url::{Host, Url};

/// A segment of message text split into plain text and strictly validated `http`/`https` links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextSegment<'a> {
    Plain(&'a str),
    Link { display: &'a str, href: String },
}

fn is_leading_wrapper(c: char) -> bool {
    matches!(c, '(' | '[' | '<' | '"' | '\'')
}

fn has_forbidden_url_chars(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_ascii_control()
            || c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            )
    })
}

/// Take off what closes the sentence and not the address. `)`, `]` and `}` stay if they were opened
/// inside. `android/.../UrlValidation.kt` follows the same rules; both use `testdata/enlaces.txt`.
pub fn trim_trailing_prose_punctuation(s: &str) -> &str {
    let count = |c: char| s.matches(c).count();
    let mut unpaired = [('(', ')'), ('[', ']'), ('{', '}')]
        .map(|(open, close)| (close, count(close).saturating_sub(count(open))));
    s.trim_end_matches(|c: char| match unpaired.iter_mut().find(|(close, _)| *close == c) {
        Some((_, left)) if *left > 0 => {
            *left -= 1;
            true
        }
        Some(_) => false,
        None => matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '>' | '"' | '\''),
    })
}

/// Strictly validate and normalize a URL candidate.
///
/// Allows ONLY `http` and `https` schemes with a valid non-empty host and zero ASCII/Unicode
/// control characters. Rejects `file:`, `javascript:`, `cmd:`, `ms-*`, etc.
pub fn validate_http_url(raw: &str) -> Option<String> {
    if raw.is_empty() || has_forbidden_url_chars(raw) {
        return None;
    }

    let trimmed = trim_trailing_prose_punctuation(raw);
    if trimmed.is_empty() || has_forbidden_url_chars(trimmed) {
        return None;
    }

    // Require explicit http:// or https:// prefix (case-insensitive) and reject extra leading
    // slashes/backslashes (e.g. `http:///no-host`, `http://\host`) that WHATWG Url::parse
    // would otherwise silently collapse into a host.
    let lower_prefix = trimmed.get(..8).unwrap_or(trimmed).to_ascii_lowercase();
    let authority_start = if lower_prefix.starts_with("http://") {
        7
    } else if lower_prefix.starts_with("https://") {
        8
    } else {
        return None;
    };
    let after_scheme = &trimmed[authority_start..];
    if after_scheme.is_empty()
        || after_scheme.starts_with('/')
        || after_scheme.starts_with('\\')
    {
        return None;
    }

    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }

    match parsed.host()? {
        Host::Domain(domain) => {
            if domain.is_empty()
                || domain.bytes().all(|b| b == b'.')
                || has_forbidden_url_chars(domain)
            {
                return None;
            }
        }
        Host::Ipv4(_) | Host::Ipv6(_) => {}
    }

    let canonical = parsed.as_str();
    if has_forbidden_url_chars(canonical) {
        return None;
    }

    Some(canonical.to_string())
}

/// Split message text into `Plain` and validated `Link` segments while preserving all whitespace,
/// newlines, and surrounding punctuation verbatim.
pub fn extract_segments(text: &str) -> Vec<TextSegment<'_>> {
    let mut segments: Vec<TextSegment<'_>> = Vec::new();
    let mut plain_start = 0usize;
    let bytes = text.as_bytes();
    let mut idx = 0usize;

    while idx < text.len() {
        let ch = text[idx..].chars().next().unwrap();
        if ch.is_whitespace() {
            idx += ch.len_utf8();
            continue;
        }

        let token_start = idx;
        while idx < text.len() {
            let c = text[idx..].chars().next().unwrap();
            if c.is_whitespace() {
                break;
            }
            idx += c.len_utf8();
        }
        let token_end = idx;
        let token = &text[token_start..token_end];

        // Strip leading wrapper characters (e.g. `(https://example.com)`).
        let mut lead_offset = 0usize;
        for c in token.chars() {
            if is_leading_wrapper(c) {
                lead_offset += c.len_utf8();
            } else {
                break;
            }
        }

        let after_lead = &token[lead_offset..];
        let trimmed = trim_trailing_prose_punctuation(after_lead);

        // Only linkify if the trimmed candidate itself has no forbidden characters and passes
        // strict http/https validation.
        if !trimmed.is_empty() {
            if let Some(href) = validate_http_url(trimmed) {
                let link_start = token_start + lead_offset;
                let link_end = link_start + trimmed.len();
                debug_assert!(link_end <= bytes.len());

                if link_start > plain_start {
                    segments.push(TextSegment::Plain(&text[plain_start..link_start]));
                }
                segments.push(TextSegment::Link {
                    display: &text[link_start..link_end],
                    href,
                });
                plain_start = link_end;
            }
        }
    }

    if plain_start < text.len() {
        segments.push(TextSegment::Plain(&text[plain_start..]));
    } else if segments.is_empty() {
        segments.push(TextSegment::Plain(""));
    }

    segments
}

/// Re-validate a URL and open it in the default browser via `open::that_detached` (no shell).
pub fn open_validated_url(raw: &str) -> Result<(), String> {
    let safe_url = validate_http_url(raw)
        .ok_or_else(|| "Enlace bloqueado: solo se permiten URLs válidas http:// o https://".to_string())?;
    open::that_detached(&safe_url)
        .map_err(|e| format!("No se pudo abrir el enlace en el navegador: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_valid_http_and_https_urls() {
        assert_eq!(
            validate_http_url("https://example.com/docs?q=1#sec"),
            Some("https://example.com/docs?q=1#sec".to_string())
        );
        assert_eq!(
            validate_http_url("http://192.168.1.10:8080/panel"),
            Some("http://192.168.1.10:8080/panel".to_string())
        );
        assert_eq!(
            validate_http_url("HTTPS://Example.COM/Path"),
            Some("https://example.com/Path".to_string())
        );
    }

    #[test]
    fn follows_the_cases_shared_with_android() {
        let data = include_str!("../../../testdata/enlaces.txt").replace("\r\n", "\n");
        let mut cases = 0;
        for line in data.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let (text, expected) = line.split_once(" => ").unwrap();
            assert_eq!(trim_trailing_prose_punctuation(text), expected, "{text}");
            cases += 1;
        }
        assert!(cases > 10);
        // A long run must not take forever.
        assert_eq!(trim_trailing_prose_punctuation(&")".repeat(65_536)), "");
    }

    #[test]
    fn trims_trailing_prose_punctuation_and_preserves_balanced_parens() {
        assert_eq!(
            validate_http_url("https://example.com/test."),
            Some("https://example.com/test".to_string())
        );
        assert_eq!(
            validate_http_url("https://example.com/test,;!?)"),
            Some("https://example.com/test".to_string())
        );
        assert_eq!(
            validate_http_url("https://example.com/test]"),
            Some("https://example.com/test".to_string())
        );
        assert_eq!(
            validate_http_url("https://en.wikipedia.org/wiki/Rust_(programming_language)."),
            Some("https://en.wikipedia.org/wiki/Rust_(programming_language)".to_string())
        );
    }

    #[test]
    fn rejects_dangerous_schemes_and_control_chars() {
        let forbidden = [
            "file:///C:/Windows/System32/cmd.exe",
            "javascript:alert(1)",
            "cmd:/c calc.exe",
            "ms-settings:windowsupdate",
            "ms-msdt:/id",
            "data:text/html,<script>alert(1)</script>",
            "ftp://example.com/file",
            "mailto:user@example.com",
            "localchat-pair://v1?fp=00",
            "https://example.com/bad\x00path",
            "https://example.com/bad\npath",
            "https://example.com/bad\rpath",
            "https://example.com/bad\tpath",
            "https://example.com/bad\x1bpath",
            "https://example.com/bad\u{202E}path",
            "https://",
            "http:///no-host",
            "example.com/no-scheme",
        ];
        for sample in forbidden {
            assert_eq!(
                validate_http_url(sample),
                None,
                "expected URL to be rejected: {sample:?}"
            );
        }
    }

    #[test]
    fn extract_segments_keeps_text_and_blocks_unsafe_links() {
        let text = "Revisa (https://example.com/a), no file:///C:/a.exe ni javascript:alert(1)!";
        let segs = extract_segments(text);
        assert_eq!(
            segs,
            vec![
                TextSegment::Plain("Revisa ("),
                TextSegment::Link {
                    display: "https://example.com/a",
                    href: "https://example.com/a".to_string(),
                },
                TextSegment::Plain("), no file:///C:/a.exe ni javascript:alert(1)!"),
            ]
        );
    }

    #[test]
    fn extract_segments_handles_trailing_punctuation_matrix() {
        let text = "Mira https://a.test/1. https://b.test/2, https://c.test/3; https://d.test/4] https://e.test/5! https://f.test/6?";
        let segs = extract_segments(text);
        let links: Vec<&str> = segs
            .iter()
            .filter_map(|s| match s {
                TextSegment::Link { display, .. } => Some(*display),
                TextSegment::Plain(_) => None,
            })
            .collect();
        assert_eq!(
            links,
            vec![
                "https://a.test/1",
                "https://b.test/2",
                "https://c.test/3",
                "https://d.test/4",
                "https://e.test/5",
                "https://f.test/6",
            ]
        );
    }
}
