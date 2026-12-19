//! Tokens never reach a log: [`redact`] masks every Slack token in a text, and [`Secret`] holds
//! one so that `Debug` and `Display` can't print it.

use std::borrow::Cow;
use std::fmt;

/// `text` with each Slack token in it (`xoxb-`, `xoxp-`, `xoxa-`, `xoxe-`, `xoxe.xoxp-`,
/// `xapp-` …) cut to its kind and `[redacted]`: `xoxb-[redacted]`.
pub fn redact(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(kind_len) = token_kind_at(bytes, i)
            && (i == 0 || !is_token_byte(bytes[i - 1]))
        {
            let mut end = i + kind_len;
            while end < bytes.len() && is_token_byte(bytes[end]) {
                end += 1;
            }
            // Only a token when something follows its kind: "xoxb-" alone, in prose, stays.
            if end > i + kind_len {
                let out = out.get_or_insert_with(|| String::with_capacity(text.len()));
                out.push_str(&text[copied..i]);
                out.push_str(&text[i..i + kind_len]);
                out.push_str("[redacted]");
                copied = end;
                i = end;
                continue;
            }
        }
        i += 1;
    }
    match out {
        None => Cow::Borrowed(text),
        Some(mut out) => {
            out.push_str(&text[copied..]);
            Cow::Owned(out)
        }
    }
}

/// The length of the token kind starting at `i` (`xoxb-` is 5, `xapp-` 5, `xoxe.` 5), if any.
fn token_kind_at(b: &[u8], i: usize) -> Option<usize> {
    let rest = &b[i..];
    if rest.starts_with(b"xapp-") {
        return Some(5);
    }
    if rest.len() >= 5 && rest.starts_with(b"xox") && rest[3].is_ascii_lowercase() && matches!(rest[4], b'-' | b'.') {
        return Some(5);
    }
    None
}

fn is_token_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_')
}

/// A token. Its text comes out only through [`Secret::expose`]; formatting it prints its kind.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    /// The token itself, for an `Authorization` header and nowhere else.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether it's an app-level token (`xapp-`), which Socket Mode needs.
    pub fn is_app_token(&self) -> bool {
        self.0.starts_with("xapp-")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret({})", redact(&self.0))
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&redact(&self.0))
    }
}

impl From<&str> for Secret {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for Secret {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_every_kind() {
        let text = "bot xoxb-123-456-abcDEF app=xapp-1-A0-99-ff user:xoxp-1-2-3 refresh xoxe-1-abc rotated xoxe.xoxp-1-zz end";
        let r = redact(text);
        assert_eq!(
            r,
            "bot xoxb-[redacted] app=xapp-[redacted] user:xoxp-[redacted] refresh xoxe-[redacted] rotated xoxe.[redacted] end"
        );
        for leaked in ["123-456", "A0-99", "abcDEF", "1-2-3", "1-zz"] {
            assert!(!r.contains(leaked), "{leaked} left in {r}");
        }
    }

    #[test]
    fn leaves_other_text_alone() {
        assert!(matches!(redact("no tokens here, xoxb- alone, Bearer"), Cow::Borrowed(_)));
        assert_eq!(redact("maxoxb-1"), "maxoxb-1", "only a token at a word's start");
        assert_eq!(redact(""), "");
    }

    #[test]
    fn secret_never_formats_its_token() {
        let s = Secret::new("xoxb-111-222-secretpart");
        assert_eq!(format!("{s}"), "xoxb-[redacted]");
        assert_eq!(format!("{s:?}"), "Secret(xoxb-[redacted])");
        assert!(!format!("{s:?} {s}").contains("secretpart"));
        assert_eq!(s.expose(), "xoxb-111-222-secretpart");
    }
}
