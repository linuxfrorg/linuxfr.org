//! Pure-Rust line/word HTML diffing for `news_versions` and `wiki_versions`.
//!
//! Mirrors `ContentHelper#htmldiff` (`app/helpers/content_helper.rb`):
//! computes semantic diffs and renders `<del class="diff">` and `<ins class="diff">`
//! with HTML-escaped content.

use std::fmt::Write;

/// A single diff operation over a text slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffOp {
    /// Unchanged text.
    Equal(String),
    /// Removed text (`<del class="diff">...</del>`).
    Delete(String),
    /// Added text (`<ins class="diff">...</ins>`).
    Insert(String),
}

/// Diff result for a `news_versions` entry compared against its previous revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsVersionDiff {
    /// HTML diff of `title`, if changed.
    pub title: Option<String>,
    /// HTML diff of `body`, if changed.
    pub body: Option<String>,
    /// HTML diff of `links`, if changed.
    pub links: Option<String>,
    /// HTML diff of `second_part`, if changed.
    pub second_part: Option<String>,
}

/// Diff result for a `wiki_versions` entry compared against its previous revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiVersionDiff {
    /// HTML diff of `body`.
    pub body: String,
}

/// Computes an HTML diff matching `ContentHelper#htmldiff(was, new)`.
///
/// Equal segments are HTML-escaped; deletions are wrapped in `<del class="diff">...</del>`
/// and insertions in `<ins class="diff">...</ins>`.
#[must_use]
pub fn htmldiff(was: Option<&str>, new: Option<&str>) -> String {
    let ops = diff_words(was.unwrap_or(""), new.unwrap_or(""));
    render_html_ops(&ops)
}

/// Computes a line-oriented HTML diff (refining changed blocks at word granularity).
#[must_use]
pub fn htmldiff_lines(was: Option<&str>, new: Option<&str>) -> String {
    let ops = diff_lines_and_words(was.unwrap_or(""), new.unwrap_or(""));
    render_html_ops(&ops)
}

/// Computes structured diffs for all changed fields of a `news_versions` revision.
#[must_use]
pub fn diff_news_version(
    prev_title: Option<&str>,
    curr_title: Option<&str>,
    prev_body: Option<&str>,
    curr_body: Option<&str>,
    prev_links: Option<&str>,
    curr_links: Option<&str>,
    prev_second_part: Option<&str>,
    curr_second_part: Option<&str>,
) -> NewsVersionDiff {
    NewsVersionDiff {
        title: (prev_title != curr_title).then(|| htmldiff(prev_title, curr_title)),
        body: (prev_body != curr_body).then(|| htmldiff_lines(prev_body, curr_body)),
        links: (prev_links != curr_links).then(|| htmldiff_lines(prev_links, curr_links)),
        second_part: (prev_second_part != curr_second_part)
            .then(|| htmldiff_lines(prev_second_part, curr_second_part)),
    }
}

/// Computes the HTML diff for a `wiki_versions` revision.
#[must_use]
pub fn diff_wiki_version(was: Option<&str>, current: Option<&str>) -> WikiVersionDiff {
    WikiVersionDiff {
        body: htmldiff_lines(was, current),
    }
}

/// Renders a list of [`DiffOp`]s into HTML with `<del class="diff">` / `<ins class="diff">`.
#[must_use]
pub fn render_html_ops(ops: &[DiffOp]) -> String {
    let mut out = String::new();
    for op in ops {
        match op {
            DiffOp::Equal(t) => push_escaped(&mut out, t),
            DiffOp::Delete(t) => {
                out.push_str(r#"<del class="diff">"#);
                push_escaped(&mut out, t);
                out.push_str("</del>");
            }
            DiffOp::Insert(t) => {
                out.push_str(r#"<ins class="diff">"#);
                push_escaped(&mut out, t);
                out.push_str("</ins>");
            }
        }
    }
    out
}

/// Computes word/punctuation-level diff operations with semantic cleanup.
#[must_use]
pub fn diff_words(was: &str, new: &str) -> Vec<DiffOp> {
    if was == new {
        return if was.is_empty() {
            Vec::new()
        } else {
            vec![DiffOp::Equal(was.to_owned())]
        };
    }

    let a = tokenize_words(was);
    let b = tokenize_words(new);
    let raw = myers_diff(&a, &b);
    cleanup_semantic(raw)
}

/// Computes line-level diff first, then refines paired Delete+Insert hunks at word granularity.
#[must_use]
pub fn diff_lines_and_words(was: &str, new: &str) -> Vec<DiffOp> {
    if was == new {
        return if was.is_empty() {
            Vec::new()
        } else {
            vec![DiffOp::Equal(was.to_owned())]
        };
    }

    let lines_a = split_lines_keep_newline(was);
    let lines_b = split_lines_keep_newline(new);
    let line_ops = myers_diff(&lines_a, &lines_b);

    let mut refined = Vec::new();
    let mut i = 0;
    while i < line_ops.len() {
        if let DiffOp::Delete(del_text) = &line_ops[i] {
            if let Some(DiffOp::Insert(ins_text)) = line_ops.get(i + 1) {
                // Refine single-line or small multi-line replacements at word level.
                if del_text.lines().count() <= 8 && ins_text.lines().count() <= 8 {
                    refined.extend(diff_words(del_text, ins_text));
                    i += 2;
                    continue;
                }
            }
        }
        refined.push(line_ops[i].clone());
        i += 1;
    }

    cleanup_semantic(refined)
}

fn split_lines_keep_newline(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split_inclusive('\n').collect()
}

fn tokenize_words(s: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut kind: Option<u8> = None; // 0 = word, 1 = whitespace, 2 = punctuation

    for (idx, ch) in s.char_indices() {
        let k = if ch.is_alphanumeric() || ch == '_' {
            0
        } else if ch.is_whitespace() {
            1
        } else {
            2
        };

        match kind {
            Some(prev) if prev == k && k != 2 => {}
            Some(_) => {
                tokens.push(&s[start..idx]);
                start = idx;
                kind = Some(k);
            }
            None => {
                kind = Some(k);
            }
        }
    }

    if start < s.len() {
        tokens.push(&s[start..]);
    }
    tokens
}

/// Myers O((N+M)D) diff algorithm over token slices, falling back to a simple
/// prefix/suffix diff if the edit distance is huge on very large inputs.
fn myers_diff(a: &[&str], b: &[&str]) -> Vec<DiffOp> {
    // Trim common prefix and suffix first to speed up large documents.
    let prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let mut suffix = 0;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];

    let mut ops = Vec::new();
    if prefix > 0 {
        ops.push(DiffOp::Equal(a[..prefix].concat()));
    }

    if !a_mid.is_empty() || !b_mid.is_empty() {
        if a_mid.is_empty() {
            ops.push(DiffOp::Insert(b_mid.concat()));
        } else if b_mid.is_empty() {
            ops.push(DiffOp::Delete(a_mid.concat()));
        } else {
            let n = a_mid.len();
            let m = b_mid.len();
            let max_d = n + m;
            // Guard memory on extreme pathological diffs (> 4000 tokens in middle).
            if max_d > 4000 {
                ops.push(DiffOp::Delete(a_mid.concat()));
                ops.push(DiffOp::Insert(b_mid.concat()));
            } else {
                let offset = max_d as isize;
                let mut v = vec![0isize; 2 * max_d + 1];
                let mut trace: Vec<Vec<isize>> = Vec::new();

                'outer: for d in 0..=max_d as isize {
                    trace.push(v.clone());
                    for k in (-d..=d).step_by(2) {
                        let k_idx = (k + offset) as usize;
                        let mut x = if k == -d || (k != d && v[k_idx - 1] < v[k_idx + 1]) {
                            v[k_idx + 1]
                        } else {
                            v[k_idx - 1] + 1
                        };
                        let mut y = x - k;
                        while (x as usize) < n && (y as usize) < m && a_mid[x as usize] == b_mid[y as usize] {
                            x += 1;
                            y += 1;
                        }
                        v[k_idx] = x;
                        if x as usize >= n && y as usize >= m {
                            break 'outer;
                        }
                    }
                }

                // Backtrack through trace
                let mut x = n as isize;
                let mut y = m as isize;
                let mut rev_ops = Vec::new();
                for (d_idx, prev_v) in trace.iter().enumerate().rev() {
                    let d = d_idx as isize;
                    if d == 0 {
                        while x > 0 && y > 0 {
                            x -= 1;
                            y -= 1;
                            rev_ops.push(DiffOp::Equal(a_mid[x as usize].to_owned()));
                        }
                        break;
                    }
                    let k = x - y;
                    let k_idx = (k + offset) as usize;
                    let prev_k = if k == -d || (k != d && prev_v[k_idx - 1] < prev_v[k_idx + 1]) {
                        k + 1
                    } else {
                        k - 1
                    };
                    let prev_x = prev_v[(prev_k + offset) as usize];
                    let prev_y = prev_x - prev_k;

                    while x > prev_x && y > prev_y {
                        x -= 1;
                        y -= 1;
                        rev_ops.push(DiffOp::Equal(a_mid[x as usize].to_owned()));
                    }
                    if x == prev_x {
                        y -= 1;
                        rev_ops.push(DiffOp::Insert(b_mid[y as usize].to_owned()));
                    } else {
                        x -= 1;
                        rev_ops.push(DiffOp::Delete(a_mid[x as usize].to_owned()));
                    }
                }
                rev_ops.reverse();
                ops.extend(rev_ops);
            }
        }
    }

    if suffix > 0 {
        ops.push(DiffOp::Equal(a[a.len() - suffix..].concat()));
    }

    coalesce(ops)
}

/// Coalesces adjacent equal, delete, and insert operations, ordering deletes before inserts.
fn coalesce(ops: Vec<DiffOp>) -> Vec<DiffOp> {
    let mut out: Vec<DiffOp> = Vec::new();
    for op in ops {
        match op {
            DiffOp::Equal(s) if s.is_empty() => {}
            DiffOp::Delete(s) if s.is_empty() => {}
            DiffOp::Insert(s) if s.is_empty() => {}
            DiffOp::Equal(s) => {
                if let Some(DiffOp::Equal(prev)) = out.last_mut() {
                    prev.push_str(&s);
                } else {
                    out.push(DiffOp::Equal(s));
                }
            }
            DiffOp::Delete(s) => {
                // Keep deletes before adjacent inserts for cleaner HTML output.
                if matches!(out.last(), Some(DiffOp::Insert(_))) {
                    let ins = out.pop().expect("checked");
                    if let Some(DiffOp::Delete(prev)) = out.last_mut() {
                        prev.push_str(&s);
                    } else {
                        out.push(DiffOp::Delete(s));
                    }
                    out.push(ins);
                } else if let Some(DiffOp::Delete(prev)) = out.last_mut() {
                    prev.push_str(&s);
                } else {
                    out.push(DiffOp::Delete(s));
                }
            }
            DiffOp::Insert(s) => {
                if let Some(DiffOp::Insert(prev)) = out.last_mut() {
                    prev.push_str(&s);
                } else {
                    out.push(DiffOp::Insert(s));
                }
            }
        }
    }
    out
}

/// Merges tiny spurious equalities (like a single space) sandwiched between edits,
/// matching `DiffPatchMatch#diff_cleanupSemantic`.
fn cleanup_semantic(ops: Vec<DiffOp>) -> Vec<DiffOp> {
    let mut ops = coalesce(ops);
    let mut changed = true;
    while changed {
        changed = false;
        let mut next: Vec<DiffOp> = Vec::with_capacity(ops.len());
        let mut i = 0;
        while i < ops.len() {
            if i + 2 < ops.len() {
                if let (
                    Some(prev),
                    DiffOp::Equal(eq),
                    Some(after),
                ) = (
                    ops.get(i).filter(|o| !matches!(o, DiffOp::Equal(_))),
                    &ops[i + 1],
                    ops.get(i + 2).filter(|o| !matches!(o, DiffOp::Equal(_))),
                ) {
                    // Merge tiny whitespace/short equalities surrounded by edits.
                    let is_tiny = eq.chars().all(char::is_whitespace) || eq.chars().count() <= 2;
                    let has_substantive_edit = op_len(prev) >= 3 || op_len(after) >= 3;
                    if is_tiny && has_substantive_edit {
                        next.push(prev.clone());
                        next.push(DiffOp::Delete(eq.clone()));
                        next.push(DiffOp::Insert(eq.clone()));
                        next.push(after.clone());
                        i += 3;
                        changed = true;
                        continue;
                    }
                }
            }
            next.push(ops[i].clone());
            i += 1;
        }
        ops = coalesce(next);
    }
    ops
}

fn op_len(op: &DiffOp) -> usize {
    match op {
        DiffOp::Equal(s) | DiffOp::Delete(s) | DiffOp::Insert(s) => s.chars().count(),
    }
}

fn push_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => {
                let _ = out.write_char(c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_diff_escapes_html_and_marks_changes() {
        let html = htmldiff(Some("Bonjour <b>monde</b>"), Some("Salut <b>monde</b> !"));
        assert!(html.contains(r#"<del class="diff">Bonjour</del><ins class="diff">Salut</ins>"#));
        assert!(html.contains("&lt;b&gt;monde&lt;/b&gt;"));
        assert!(html.contains(r#"<ins class="diff"> !</ins>"#));
    }

    #[test]
    fn news_version_diff_skips_unchanged_fields() {
        let diff = diff_news_version(
            Some("Titre A"),
            Some("Titre A"),
            Some("Ligne 1\nLigne 2"),
            Some("Ligne 1\nLigne 3"),
            None,
            None,
            Some("Suite"),
            Some("Suite"),
        );
        assert!(diff.title.is_none());
        assert!(diff.links.is_none());
        assert!(diff.second_part.is_none());
        let body = diff.body.expect("body changed");
        assert!(body.contains(r#"<del class="diff">2</del><ins class="diff">3</ins>"#));
    }
}
