//! Pure-Rust HTML truncator matching `lib/lftruncator.rb` and `html_truncator`.
//!
//! `LFTruncator` removes `<img>` elements and `.sommaire` / `.toc` elements before
//! truncating the HTML fragment to a maximum number of words (or characters),
//! inserting `ellipsis` inside the deepest open text-bearing element and closing
//! all remaining open tags cleanly.

use std::collections::HashSet;

const DEFAULT_ELLIPSIS: &str = "[...](suite)";

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Options controlling HTML truncation behavior.
#[derive(Debug, Clone)]
pub struct TruncateOptions {
    /// Ellipsis appended inside the truncated HTML when truncation occurs.
    /// Defaults to `"[...](suite)"` (matching `LFTruncator::DEFAULT_OPTIONS`).
    pub ellipsis: String,
    /// When `true`, `max` counts Unicode scalar characters instead of words.
    /// Defaults to `false` (word-count mode).
    pub length_in_chars: bool,
    /// When `true`, strips all `<img>` tags before truncating (`LFTruncator` behavior).
    pub strip_images: bool,
    /// When `true`, strips elements having class `sommaire` or `toc` (`LFTruncator` behavior).
    pub strip_toc: bool,
}

impl Default for TruncateOptions {
    fn default() -> Self {
        Self {
            ellipsis: DEFAULT_ELLIPSIS.to_owned(),
            length_in_chars: false,
            strip_images: true,
            strip_toc: true,
        }
    }
}

impl TruncateOptions {
    /// Options matching generic `HTML_Truncator` without `LFTruncator`'s `img`/`.toc` removal.
    #[must_use]
    pub fn html_truncator() -> Self {
        Self {
            ellipsis: "...".to_owned(),
            length_in_chars: false,
            strip_images: false,
            strip_toc: false,
        }
    }
}

/// Truncates an HTML fragment with LinuxFr defaults (`strip_images = true`, `strip_toc = true`,
/// `ellipsis = "[...](suite)"`, word-count mode).
#[must_use]
pub fn lf_truncate(html: &str, max_words: usize) -> String {
    truncate(html, max_words, None)
}

/// Truncates an HTML fragment using the provided options (or [`TruncateOptions::default()`] if `None`).
#[must_use]
pub fn truncate(html: &str, max: usize, opts: Option<TruncateOptions>) -> String {
    let opts = opts.unwrap_or_default();
    truncate_with_status(html, max, &opts).0
}

/// Truncates an HTML fragment and returns `(truncated_html, was_truncated)`.
#[must_use]
pub fn truncate_with_status(html: &str, max: usize, opts: &TruncateOptions) -> (String, bool) {
    if html.is_empty() {
        return (String::new(), false);
    }

    let tokens = tokenize_html(html);
    let filtered = filter_tokens(tokens, opts.strip_images, opts.strip_toc);

    if max == 0 {
        let has_content = filtered
            .iter()
            .any(|tok| matches!(tok, Token::Text(t) if !t.trim().is_empty()));
        if has_content {
            return (opts.ellipsis.clone(), true);
        }
        return (render_tokens(&filtered), false);
    }

    let mut out = String::with_capacity(html.len().min(4096));
    let mut open_tags: Vec<String> = Vec::new();
    let mut count: usize = 0;
    let mut truncated = false;
    let mut ellipsis_written = false;

    for token in &filtered {
        if truncated {
            break;
        }
        match token {
            Token::OpenTag { name, raw, self_closing } => {
                out.push_str(raw);
                if !self_closing && !is_void_tag(name) {
                    open_tags.push(name.clone());
                }
            }
            Token::CloseTag { name, raw } => {
                if let Some(pos) = open_tags.iter().rposition(|t| t == name) {
                    // Close any unclosed inner tags first so markup stays balanced.
                    while open_tags.len() > pos + 1 {
                        if let Some(inner) = open_tags.pop() {
                            out.push_str("</");
                            out.push_str(&inner);
                            out.push('>');
                        }
                    }
                    open_tags.pop();
                    out.push_str(raw);
                }
            }
            Token::Comment(raw) => {
                out.push_str(raw);
            }
            Token::Text(text) => {
                if opts.length_in_chars {
                    let text_len = decoded_char_len(text);
                    if count + text_len > max {
                        let remaining = max.saturating_sub(count);
                        let slice = take_decoded_chars(text, remaining);
                        out.push_str(slice.trim_end());
                        out.push_str(&opts.ellipsis);
                        ellipsis_written = true;
                        truncated = true;
                    } else {
                        out.push_str(text);
                        count += text_len;
                    }
                } else {
                    let (kept, added_words, cut) = take_words(text, max.saturating_sub(count));
                    out.push_str(kept);
                    count += added_words;
                    if cut {
                        if !kept.is_empty() && !kept.ends_with(char::is_whitespace) {
                            out.push(' ');
                        }
                        out.push_str(&opts.ellipsis);
                        ellipsis_written = true;
                        truncated = true;
                    }
                }
            }
        }
    }

    if truncated && !ellipsis_written {
        out.push_str(&opts.ellipsis);
    }

    while let Some(tag) = open_tags.pop() {
        out.push_str("</");
        out.push_str(&tag);
        out.push('>');
    }

    (out, truncated)
}

#[derive(Debug, Clone)]
enum Token {
    OpenTag {
        name: String,
        raw: String,
        self_closing: bool,
    },
    CloseTag {
        name: String,
        raw: String,
    },
    Comment(String),
    Text(String),
}

fn is_void_tag(name: &str) -> bool {
    VOID_ELEMENTS.contains(&name)
}

fn tokenize_html(html: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    let end_idx = i + 4 + end + 3;
                    tokens.push(Token::Comment(html[i..end_idx].to_owned()));
                    i = end_idx;
                    continue;
                }
            }

            if let Some(tag_end) = find_tag_end(&html[i..]) {
                let end_idx = i + tag_end + 1;
                let raw = &html[i..end_idx];
                let inner = raw[1..raw.len() - 1].trim();
                if let Some(rest) = inner.strip_prefix('/') {
                    let name = rest
                        .split(|c: char| c.is_whitespace() || c == '/')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if !name.is_empty() {
                        tokens.push(Token::CloseTag {
                            name,
                            raw: raw.to_owned(),
                        });
                        i = end_idx;
                        continue;
                    }
                } else if !inner.is_empty()
                    && inner
                        .as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_alphabetic())
                {
                    let self_closing = inner.ends_with('/');
                    let name = inner
                        .trim_end_matches('/')
                        .split(|c: char| c.is_whitespace())
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    tokens.push(Token::OpenTag {
                        name,
                        raw: raw.to_owned(),
                        self_closing,
                    });
                    i = end_idx;
                    continue;
                }
            }
        }

        // Consume text until next '<' (or at least 1 byte if '<' wasn't a valid tag)
        let start = i;
        i += html[i..].chars().next().map_or(1, char::len_utf8);
        while i < len && bytes[i] != b'<' {
            i += 1;
        }
        tokens.push(Token::Text(html[start..i].to_owned()));
    }

    tokens
}

fn find_tag_end(slice: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in slice.bytes().enumerate().skip(1) {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(idx),
                _ => {}
            },
        }
    }
    None
}

fn filter_tokens(tokens: Vec<Token>, strip_images: bool, strip_toc: bool) -> Vec<Token> {
    if !strip_images && !strip_toc {
        return tokens;
    }

    let mut out = Vec::with_capacity(tokens.len());
    let mut skip_stack: Vec<String> = Vec::new();

    for token in tokens {
        if !skip_stack.is_empty() {
            match &token {
                Token::OpenTag {
                    name,
                    self_closing,
                    ..
                } => {
                    if !self_closing && !is_void_tag(name) {
                        skip_stack.push(name.clone());
                    }
                }
                Token::CloseTag { name, .. } => {
                    if let Some(pos) = skip_stack.iter().rposition(|t| t == name) {
                        skip_stack.truncate(pos);
                    }
                }
                Token::Text(_) | Token::Comment(_) => {}
            }
            continue;
        }

        match &token {
            Token::OpenTag {
                name,
                raw,
                self_closing,
            } => {
                if strip_images && name == "img" {
                    continue;
                }
                if strip_toc && has_toc_class(raw) {
                    if !self_closing && !is_void_tag(name) {
                        skip_stack.push(name.clone());
                    }
                    continue;
                }
                out.push(token);
            }
            _ => out.push(token),
        }
    }

    out
}

fn has_toc_class(raw_tag: &str) -> bool {
    let classes = extract_classes(raw_tag);
    classes.contains("sommaire") || classes.contains("toc")
}

fn extract_classes(raw_tag: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    let lower = raw_tag.to_ascii_lowercase();
    let Some(idx) = lower.find("class") else {
        return set;
    };
    let rest = raw_tag[idx + 5..].trim_start();
    let Some(rest) = rest.strip_prefix('=') else {
        return set;
    };
    let rest = rest.trim_start();
    let val = if let Some(after_q) = rest.strip_prefix('"') {
        after_q.split('"').next().unwrap_or("")
    } else if let Some(after_q) = rest.strip_prefix('\'') {
        after_q.split('\'').next().unwrap_or("")
    } else {
        rest.split(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .next()
            .unwrap_or("")
    };
    for cls in val.split_whitespace() {
        set.insert(cls.to_owned());
    }
    set
}

fn render_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    for tok in tokens {
        match tok {
            Token::OpenTag { raw, .. }
            | Token::CloseTag { raw, .. }
            | Token::Comment(raw)
            | Token::Text(raw) => out.push_str(raw),
        }
    }
    out
}

/// Counts words in `text` and returns `(prefix_slice, words_consumed, was_cut)` when at most
/// `remaining_words` may be kept.
fn take_words(text: &str, remaining_words: usize) -> (&str, usize, bool) {
    let mut words = 0;
    let mut in_word = false;
    let mut last_word_end = 0;

    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if in_word {
                last_word_end = idx;
                in_word = false;
            }
        } else if !in_word {
            if words == remaining_words {
                let prefix = if last_word_end == 0 {
                    ""
                } else {
                    &text[..last_word_end]
                };
                return (prefix, words, true);
            }
            words += 1;
            in_word = true;
        }
    }

    (text, words, false)
}

/// Counts logical characters in HTML text, treating HTML entities like `&amp;` or `&#160;` as 1 char.
fn decoded_char_len(text: &str) -> usize {
    let mut count = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '&' {
            if let Some(semi) = text[idx + 1..].find(';') {
                let entity = &text[idx + 1..idx + 1 + semi];
                if semi <= 12
                    && !entity.is_empty()
                    && entity
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '#')
                {
                    count += 1;
                    while let Some(&(next_idx, _)) = chars.peek() {
                        if next_idx <= idx + 1 + semi {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    continue;
                }
            }
        }
        count += 1;
    }
    count
}

fn take_decoded_chars(text: &str, max_chars: usize) -> &str {
    if max_chars == 0 {
        return "";
    }
    let mut count = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if count == max_chars {
            return &text[..idx];
        }
        if ch == '&' {
            if let Some(semi) = text[idx + 1..].find(';') {
                let entity = &text[idx + 1..idx + 1 + semi];
                if semi <= 12
                    && !entity.is_empty()
                    && entity
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '#')
                {
                    count += 1;
                    while let Some(&(next_idx, _)) = chars.peek() {
                        if next_idx <= idx + 1 + semi {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    continue;
                }
            }
        }
        count += 1;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_images_and_toc_and_closes_tags() {
        let html = r#"<h2 class="sommaire">Sommaire</h2><ul class="toc"><li>One</li></ul><p>Un <img src="x.png"/> deux <strong>trois quatre</strong> cinq.</p>"#;
        let truncated = lf_truncate(html, 3);
        assert_eq!(
            truncated,
            "<p>Un  deux <strong>trois [...](suite)</strong></p>"
        );
    }

    #[test]
    fn does_not_append_ellipsis_when_within_limit() {
        let html = "<p>Bonjour le monde</p>";
        let (out, cut) = truncate_with_status(html, 10, &TruncateOptions::default());
        assert!(!cut);
        assert_eq!(out, "<p>Bonjour le monde</p>");
    }

    #[test]
    fn truncates_in_char_mode() {
        let opts = TruncateOptions {
            ellipsis: "…".to_owned(),
            length_in_chars: true,
            strip_images: true,
            strip_toc: true,
        };
        let (out, cut) = truncate_with_status("<p>Bonjour &amp; salut</p>", 9, &opts);
        assert!(cut);
        assert_eq!(out, "<p>Bonjour &amp;…</p>");
    }
}
