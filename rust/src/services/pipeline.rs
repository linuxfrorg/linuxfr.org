//! LinuxFr's wiki/Markdown-to-HTML pipeline.
//!
//! Ports `html-pipeline-linuxfr` (`HTML::Pipeline::LinuxFr.render` and `.sanitize`):
//! - CommonMark + GFM (tables, strikethrough, footnotes, tasklists, definition lists, math) via `pulldown-cmark`
//! - LinuxFr wiki links: `[[[Internal Page]]]` -> `/wiki/...`, `[[Wikipedia]]` / `[[de:Wikipedia]]` -> `https://fr.wikipedia.org/wiki/...`
//! - Spoiler syntax (`::: spoiler ... :::`, `>! ...`, `||...||`) with `.spoiler` classes
//! - Syntax highlighting wrapper classes (`.highlight`, `.highlight-<lang>`, `.language-<lang>`, Pygments token classes)
//! - Table of contents (`[[_TOC_]]`, `.sommaire`, `ul.toc`, `id="toc_N"`) and `toc_for`
//! - LaTeX math (`$...$`, `$$...$$`) via an async `svgtex` HTTP call hook
//! - Bare-URL autolinking outside `<a>`, `<code>`, `<pre>`
//! - HTML sanitization via `ammonia` with optional `rel="nofollow"`

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;

use ammonia::Builder;
use pulldown_cmark::{CodeBlockKind, CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Configuration and per-render context for the LinuxFr Markdown pipeline.
#[derive(Debug, Clone)]
pub struct PipelineContext {
    /// Add `nofollow` on `<a>` links (e.g., for comments from accounts with `karma < 50`).
    pub nofollow: bool,
    /// Shift Markdown heading levels down (`1` means `#` -> `<h2>`, matching LinuxFr).
    pub heading_offset: u8,
    /// Automatically prepend `<h2 class="sommaire" id="sommaire">Sommaire</h2><ul class="toc">...</ul>`
    /// even without an explicit `[[_TOC_]]` marker.
    pub enable_toc: bool,
    /// Optional `svgtex` HTTP endpoint URL (e.g., `"http://127.0.0.1:8000"`).
    pub svgtex_url: Option<String>,
    /// Public base URL of the site (used for internal link detection).
    pub my_public_url: String,
    /// Public image proxy base URL.
    pub img_public_url: String,
    /// Add `highlight` / `highlight-<lang>` classes to fenced code blocks.
    pub syntax_classes: bool,
    /// Autolink bare `http(s)://` URLs in rendered text nodes.
    pub autolink: bool,
    /// Request timeout for `svgtex` HTTP calls.
    pub svgtex_timeout: Duration,
}

impl Default for PipelineContext {
    fn default() -> Self {
        Self {
            nofollow: false,
            heading_offset: 1,
            enable_toc: false,
            svgtex_url: std::env::var("SVGTEX_URL").ok().filter(|s| !s.is_empty()),
            my_public_url: "https://linuxfr.org".to_owned(),
            img_public_url: "https://img.linuxfr.org".to_owned(),
            syntax_classes: true,
            autolink: true,
            svgtex_timeout: Duration::from_secs(3),
        }
    }
}

impl PipelineContext {
    /// Context preset for comments (`nofollow` when karma < 50).
    #[must_use]
    pub fn for_comment(nofollow: bool) -> Self {
        Self {
            nofollow,
            ..Self::default()
        }
    }

    /// Context preset for news / redaction second part (with automatic TOC).
    #[must_use]
    pub fn with_toc() -> Self {
        Self {
            enable_toc: true,
            ..Self::default()
        }
    }
}

/// Hook for rendering TeX/LaTeX math formulas (e.g. via an `svgtex` HTTP service).
pub trait SvgtexHook: Send + Sync {
    /// Renders a TeX expression (`display = true` for `$$...$$`, `false` for `$...$`)
    /// into safe HTML markup (typically `<svg ...>` or `<img class="mathjax" ...>`).
    fn render_math<'a>(
        &'a self,
        tex: &'a str,
        display: bool,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<String>> + Send + 'a>>;
}

/// Default HTTP `svgtex` client using `laravel::http::client` (`reqwest`).
#[derive(Debug, Clone)]
pub struct HttpSvgtexClient {
    /// Base URL of the `svgtex` HTTP service (e.g. `"http://127.0.0.1:8000"`).
    pub endpoint: String,
    /// Timeout for each `svgtex` request.
    pub timeout: Duration,
}

#[derive(Serialize)]
struct SvgtexRequest<'a> {
    q: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    format: &'a str,
}

#[derive(Deserialize)]
struct SvgtexJsonResponse {
    svg: Option<String>,
    html: Option<String>,
    error: Option<String>,
}

impl HttpSvgtexClient {
    /// Creates a new HTTP `svgtex` client pointing at `endpoint`.
    #[must_use]
    pub fn new(endpoint: impl Into<String>, timeout: Duration) -> Self {
        Self {
            endpoint: endpoint.into(),
            timeout,
        }
    }
}

impl SvgtexHook for HttpSvgtexClient {
    fn render_math<'a>(
        &'a self,
        tex: &'a str,
        display: bool,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<String>> + Send + 'a>> {
        Box::pin(async move {
            let kind = if display { "tex" } else { "inline-tex" };
            let payload = SvgtexRequest {
                q: tex,
                kind,
                format: "svg",
            };

            let response = laravel::http::client::post(&self.endpoint)
                .timeout(self.timeout)
                .accept_json()
                .json(&payload)
                .ensure_successful()
                .await
                .map_err(|e| anyhow::anyhow!("svgtex HTTP request failed: {e}"))?;

            let body = response.text().to_owned();
            let trimmed = body.trim();

            if trimmed.starts_with('{') {
                if let Ok(parsed) = serde_json::from_str::<SvgtexJsonResponse>(trimmed) {
                    if let Some(err) = parsed.error {
                        anyhow::bail!("svgtex error: {err}");
                    }
                    if let Some(svg) = parsed.svg.or(parsed.html) {
                        return Ok(sanitize_svg_fragment(&svg, tex, display));
                    }
                }
            }

            if trimmed.starts_with("<svg") || trimmed.starts_with("<img") {
                return Ok(sanitize_svg_fragment(trimmed, tex, display));
            }

            anyhow::bail!("unexpected svgtex response payload")
        })
    }
}

/// Fallback `svgtex` hook that renders TeX expressions without network calls.
#[derive(Debug, Default, Clone, Copy)]
pub struct FallbackSvgtexHook;

impl SvgtexHook for FallbackSvgtexHook {
    fn render_math<'a>(
        &'a self,
        tex: &'a str,
        display: bool,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<String>> + Send + 'a>> {
        Box::pin(async move { Ok(fallback_math_html(tex, display)) })
    }
}

/// Renders LinuxFr Markdown synchronously (without making network calls to `svgtex`).
#[must_use]
pub fn render(markdown: &str, ctx: &PipelineContext) -> String {
    render_with_math_resolver(markdown, ctx, |tex, display| fallback_math_html(tex, display))
}

/// Renders LinuxFr Markdown asynchronously, calling `svgtex` over HTTP if `ctx.svgtex_url` is set.
pub async fn render_async(markdown: &str, ctx: &PipelineContext) -> String {
    if let Some(endpoint) = ctx.svgtex_url.as_deref() {
        let client = HttpSvgtexClient::new(endpoint, ctx.svgtex_timeout);
        render_with_hook(markdown, ctx, &client).await
    } else {
        render(markdown, ctx)
    }
}

/// Renders LinuxFr Markdown asynchronously with a custom [`SvgtexHook`].
pub async fn render_with_hook<H: SvgtexHook>(
    markdown: &str,
    ctx: &PipelineContext,
    hook: &H,
) -> String {
    let prepared = prepare_markdown(markdown, ctx);
    let mut resolved_math = Vec::with_capacity(prepared.math_items.len());
    for item in &prepared.math_items {
        let rendered = match hook.render_math(&item.tex, item.display).await {
            Ok(svg_html) => svg_html,
            Err(_) => fallback_math_html(&item.tex, item.display),
        };
        resolved_math.push(rendered);
    }
    finalize_html(prepared.sanitized_html, &resolved_math, ctx)
}

fn render_with_math_resolver<F>(markdown: &str, ctx: &PipelineContext, mut resolver: F) -> String
where
    F: FnMut(&str, bool) -> String,
{
    let prepared = prepare_markdown(markdown, ctx);
    let resolved_math: Vec<String> = prepared
        .math_items
        .iter()
        .map(|item| resolver(&item.tex, item.display))
        .collect();
    finalize_html(prepared.sanitized_html, &resolved_math, ctx)
}

/// Sanitizes an existing HTML fragment using LinuxFr's `ammonia` whitelist
/// (`HTML::Pipeline::LinuxFr.sanitize`).
#[must_use]
pub fn sanitize(html: &str, nofollow: bool) -> String {
    build_sanitizer(nofollow).clean(html).to_string()
}

/// Extracts the table of contents from rendered HTML, matching `ActiveRecord::Base#toc_for`
/// (`doc.css(".sommaire,.toc,#sommaire,#sommaire+ul")`).
#[must_use]
pub fn toc_for(html: &str) -> String {
    static RE_TOC: OnceLock<Regex> = OnceLock::new();
    let re = RE_TOC.get_or_init(|| {
        Regex::new(
            r#"(?is)(<h[1-6][^>]*(?:id="sommaire"|class="[^"]*\bsommaire\b[^"]*")[^>]*>.*?</h[1-6]>)?\s*(<ul[^>]*class="[^"]*\btoc\b[^"]*"[^>]*>.*?</ul>)"#,
        )
        .expect("valid toc regex")
    });

    let mut out = String::new();
    for cap in re.captures_iter(html) {
        if let Some(h) = cap.get(1) {
            out.push_str(h.as_str());
        }
        if let Some(ul) = cap.get(2) {
            out.push_str(ul.as_str());
        }
    }
    out
}

/// Rewrites leading `N.D.M. :` in news paragraphs into `<abbr title="Note de la modération">`,
/// matching `News#wikify_fields`.
#[must_use]
pub fn wikify_ndm(html: &str) -> String {
    static RE_NDM: OnceLock<Regex> = OnceLock::new();
    let re = RE_NDM.get_or_init(|| {
        Regex::new(r"^<p>N\.?\p{Z}?[Dd]\.?\p{Z}?M\.?\p{Z}?:").expect("valid NDM regex")
    });
    re.replace(html, r#"<p><abbr title="Note de la modération">N.&#x202f;D.&#x202f;M.&#xa0;:</abbr>"#)
        .into_owned()
}

struct MathItem {
    tex: String,
    display: bool,
}

struct PreparedRender {
    sanitized_html: String,
    math_items: Vec<MathItem>,
}

struct TocEntry {
    id: String,
    level: u8,
    text: String,
}

fn prepare_markdown(markdown: &str, ctx: &PipelineContext) -> PreparedRender {
    let preprocessed = preprocess_spoilers_and_links(markdown);
    let has_toc_marker = preprocessed.contains("[[_TOC_]]");

    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_MATH);
    options.insert(Options::ENABLE_DEFINITION_LIST);
    options.insert(Options::ENABLE_GFM);

    let parser = Parser::new_ext(&preprocessed, options);

    let mut math_items: Vec<MathItem> = Vec::new();
    let mut toc_entries: Vec<TocEntry> = Vec::new();
    let mut html_out = String::with_capacity(markdown.len() * 2);

    let mut in_heading: Option<(u8, String)> = None;
    let mut in_code_block = false;
    let mut code_lang: Option<String> = None;
    let mut code_buf = String::new();
    let mut heading_counter: usize = 0;

    // Collect transformed events or write directly with custom handling for headings,
    // code blocks, inline spoilers, and math placeholders.
    let mut sub_events: Vec<Event<'_>> = Vec::new();

    for event in parser {
        if in_code_block {
            match event {
                Event::End(TagEnd::CodeBlock) => {
                    in_code_block = false;
                    emit_code_block(&mut html_out, code_lang.as_deref(), &code_buf, ctx.syntax_classes);
                    code_lang = None;
                    code_buf.clear();
                }
                Event::Text(t) => code_buf.push_str(&t),
                _ => {}
            }
            continue;
        }

        if let Some((lvl, ref mut heading_text)) = in_heading {
            match &event {
                Event::End(TagEnd::Heading(_)) => {
                    let id = format!("toc_{heading_counter}");
                    heading_counter += 1;
                    let text = heading_text.trim().to_owned();
                    let shifted = shift_heading_level(lvl, ctx.heading_offset);

                    let mut inner = String::new();
                    let taken = std::mem::take(&mut sub_events);
                    pulldown_cmark::html::push_html(&mut inner, taken.into_iter());

                    html_out.push_str(&format!("<h{shifted} id=\"{id}\">{inner}</h{shifted}>\n"));
                    toc_entries.push(TocEntry {
                        id,
                        level: shifted,
                        text,
                    });
                    in_heading = None;
                }
                Event::Text(t) | Event::Code(t) => {
                    heading_text.push_str(t);
                    sub_events.push(event);
                }
                _ => sub_events.push(event),
            }
            continue;
        }

        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code_block = true;
                code_buf.clear();
                code_lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        let lang = info.split_whitespace().next().unwrap_or("").trim();
                        if lang.is_empty() {
                            None
                        } else {
                            Some(lang.to_owned())
                        }
                    }
                    CodeBlockKind::Indented => None,
                };
            }
            Event::Start(Tag::Heading { level, .. }) => {
                in_heading = Some((heading_level_num(level), String::new()));
                sub_events.clear();
            }
            Event::InlineMath(tex) => {
                let idx = math_items.len();
                math_items.push(MathItem {
                    tex: tex.into_string(),
                    display: false,
                });
                html_out.push_str(&format!(r#"<span data-math-idx="{idx}">MATH_{idx}</span>"#));
            }
            Event::DisplayMath(tex) => {
                let idx = math_items.len();
                math_items.push(MathItem {
                    tex: tex.into_string(),
                    display: true,
                });
                html_out.push_str(&format!(r#"<div data-math-idx="{idx}">MATH_{idx}</div>"#));
            }
            Event::Text(text) => {
                // Convert inline spoilers `||secret||` inside non-code text nodes.
                if text.contains("||") {
                    let replaced = replace_inline_spoilers(&text);
                    pulldown_cmark::html::push_html(
                        &mut html_out,
                        std::iter::once(Event::Html(CowStr::from(replaced))),
                    );
                } else {
                    pulldown_cmark::html::push_html(&mut html_out, std::iter::once(Event::Text(text)));
                }
            }
            other => {
                pulldown_cmark::html::push_html(&mut html_out, std::iter::once(other));
            }
        }
    }

    if (ctx.enable_toc || has_toc_marker) && !toc_entries.is_empty() {
        let toc_html = render_toc(&toc_entries);
        if has_toc_marker {
            html_out = html_out
                .replace("<p>[[_TOC_]]</p>", &toc_html)
                .replace("[[_TOC_]]", &toc_html);
        } else {
            html_out = format!("{toc_html}\n{html_out}");
        }
    } else if has_toc_marker {
        html_out = html_out.replace("<p>[[_TOC_]]</p>", "").replace("[[_TOC_]]", "");
    }

    // Sanitize with ammonia while allowing math placeholders temporarily via class or custom span/div
    let mut builder = build_sanitizer(ctx.nofollow);
    builder.add_tag_attributes("span", &["data-math-idx"]);
    builder.add_tag_attributes("div", &["data-math-idx"]);
    let sanitized_html = builder.clean(&html_out).to_string();

    PreparedRender {
        sanitized_html,
        math_items,
    }
}

fn finalize_html(mut html: String, resolved_math: &[String], ctx: &PipelineContext) -> String {
    for (idx, math_html) in resolved_math.iter().enumerate() {
        let span_marker = format!(r#"<span data-math-idx="{idx}">MATH_{idx}</span>"#);
        let div_marker = format!(r#"<div data-math-idx="{idx}">MATH_{idx}</div>"#);
        if html.contains(&span_marker) {
            html = html.replace(&span_marker, math_html);
        } else if html.contains(&div_marker) {
            html = html.replace(&div_marker, math_html);
        }
    }

    if ctx.autolink {
        html = autolink_html(&html, ctx.nofollow);
    }

    html
}

fn heading_level_num(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn shift_heading_level(level: u8, offset: u8) -> u8 {
    level.saturating_add(offset).clamp(1, 6)
}

fn emit_code_block(out: &mut String, lang: Option<&str>, code: &str, syntax_classes: bool) {
    let escaped_code = escape_html_text(code);
    match (lang, syntax_classes) {
        (Some(l), true) => {
            let clean_lang: String = l
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if clean_lang.is_empty() {
                out.push_str("<pre class=\"highlight\"><code>");
            } else {
                out.push_str(&format!(
                    "<pre class=\"highlight highlight-{clean_lang}\"><code class=\"language-{clean_lang}\">"
                ));
            }
        }
        (Some(l), false) => {
            let clean_lang: String = l
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if clean_lang.is_empty() {
                out.push_str("<pre><code>");
            } else {
                out.push_str(&format!("<pre><code class=\"language-{clean_lang}\">"));
            }
        }
        (None, true) => out.push_str("<pre class=\"highlight\"><code>"),
        (None, false) => out.push_str("<pre><code>"),
    }
    out.push_str(&escaped_code);
    out.push_str("</code></pre>\n");
}

fn render_toc(entries: &[TocEntry]) -> String {
    let min_level = entries.iter().map(|e| e.level).min().unwrap_or(2);
    let mut out = String::from("<h2 class=\"sommaire\" id=\"sommaire\">Sommaire</h2>\n<ul class=\"toc\">\n");
    let mut current_depth = 0usize;

    for entry in entries {
        let depth = usize::from(entry.level.saturating_sub(min_level));
        while current_depth < depth {
            out.push_str("<ul>\n");
            current_depth += 1;
        }
        while current_depth > depth {
            out.push_str("</ul>\n");
            current_depth -= 1;
        }
        out.push_str(&format!(
            "<li><a href=\"#{}\">{}</a></li>\n",
            entry.id,
            escape_html_text(&entry.text)
        ));
    }

    while current_depth > 0 {
        out.push_str("</ul>\n");
        current_depth -= 1;
    }
    out.push_str("</ul>");
    out
}

/// Preprocesses fenced/inline-code-aware wiki links (`[[[...]]]`, `[[...]]`) and block spoilers
/// (`::: spoiler ... :::` and `>! ...`).
fn preprocess_spoilers_and_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 64);
    let mut in_fenced_code = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;
    let mut in_spoiler_block = false;
    let mut spoiler_summary = String::new();
    let mut spoiler_body = String::new();
    let mut gt_spoiler_lines: Vec<String> = Vec::new();

    let flush_gt_spoiler = |lines: &mut Vec<String>, out: &mut String| {
        if lines.is_empty() {
            return;
        }
        out.push_str("<div class=\"spoiler\">\n\n");
        for l in lines.drain(..) {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("\n</div>\n");
    };

    for raw_line in input.lines() {
        let trimmed = raw_line.trim_start();
        if let Some((ch, count)) = detect_fence(trimmed) {
            if !in_fenced_code {
                flush_gt_spoiler(&mut gt_spoiler_lines, &mut out);
                in_fenced_code = true;
                fence_char = ch;
                fence_len = count;
                out.push_str(raw_line);
                out.push('\n');
                continue;
            } else if ch == fence_char && count >= fence_len && trimmed.trim_matches(ch).is_empty() {
                in_fenced_code = false;
                out.push_str(raw_line);
                out.push('\n');
                continue;
            }
        }

        if in_fenced_code {
            out.push_str(raw_line);
            out.push('\n');
            continue;
        }

        if !in_spoiler_block {
            if let Some(rest) = trimmed.strip_prefix(":::spoiler").or_else(|| trimmed.strip_prefix("::: spoiler")) {
                flush_gt_spoiler(&mut gt_spoiler_lines, &mut out);
                in_spoiler_block = true;
                let title = rest.trim();
                spoiler_summary = if title.is_empty() {
                    "Spoiler".to_owned()
                } else {
                    title.to_owned()
                };
                spoiler_body.clear();
                continue;
            }
        } else if trimmed == ":::" {
            in_spoiler_block = false;
            out.push_str(&format!(
                "<details class=\"spoiler\"><summary>{}</summary>\n\n{}\n</details>\n",
                escape_html_text(&spoiler_summary),
                transform_line_outside_code(&spoiler_body)
            ));
            spoiler_body.clear();
            continue;
        } else {
            spoiler_body.push_str(raw_line);
            spoiler_body.push('\n');
            continue;
        }

        if let Some(after_gt) = trimmed.strip_prefix(">!") {
            let content = after_gt.strip_prefix(' ').unwrap_or(after_gt);
            gt_spoiler_lines.push(transform_line_outside_code(content));
            continue;
        } else if !gt_spoiler_lines.is_empty() {
            flush_gt_spoiler(&mut gt_spoiler_lines, &mut out);
        }

        out.push_str(&transform_line_outside_code(raw_line));
        out.push('\n');
    }

    flush_gt_spoiler(&mut gt_spoiler_lines, &mut out);
    if in_spoiler_block {
        out.push_str(&format!(
            "<details class=\"spoiler\"><summary>{}</summary>\n\n{}\n</details>\n",
            escape_html_text(&spoiler_summary),
            transform_line_outside_code(&spoiler_body)
        ));
    }

    out
}

fn detect_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    (count >= 3).then_some((first, count))
}

/// Transforms `[[[...]]]` and `[[...]]` links outside inline `` `code` `` spans.
fn transform_line_outside_code(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;

    while let Some(bt_pos) = rest.find('`') {
        let before = &rest[..bt_pos];
        out.push_str(&transform_wikilinks(before));

        let after_bt = &rest[bt_pos..];
        let tick_count = after_bt.bytes().take_while(|&b| b == b'`').count();
        let needle = &after_bt[..tick_count];
        if let Some(close_rel) = after_bt[tick_count..].find(needle) {
            let end = tick_count + close_rel + tick_count;
            out.push_str(&after_bt[..end]);
            rest = &after_bt[end..];
        } else {
            out.push_str(after_bt);
            rest = "";
            break;
        }
    }

    if !rest.is_empty() {
        out.push_str(&transform_wikilinks(rest));
    }
    out
}

fn transform_wikilinks(text: &str) -> String {
    static RE_INTERNAL: OnceLock<Regex> = OnceLock::new();
    static RE_WIKI: OnceLock<Regex> = OnceLock::new();

    // Internal LinuxFr wiki links: [[[Page]]] or [[[Page|Label]]]
    let re_internal = RE_INTERNAL.get_or_init(|| {
        Regex::new(r"\[\[\[([^\]\n|]+?)(?:\|([^\]\n]+?))?\]\]\]").expect("valid internal wikilink regex")
    });
    let stage1 = re_internal.replace_all(text, |caps: &regex::Captures<'_>| {
        let target = caps[1].trim();
        let label = caps.get(2).map_or(target, |m| m.as_str().trim());
        let slug = wiki_slug(target);
        format!("[{label}](/wiki/{slug})")
    });

    // External Wikipedia/Wiktionary links: [[Article]], [[de:Wikipedia]], [[Article|Label]]
    let re_wiki = RE_WIKI.get_or_init(|| {
        Regex::new(r"\[\[([^\]\n|]+?)(?:\|([^\]\n]+?))?\]\]").expect("valid wikipedia link regex")
    });
    re_wiki
        .replace_all(&stage1, |caps: &regex::Captures<'_>| {
            let raw_target = caps[1].trim();
            if raw_target == "_TOC_" {
                return "[[_TOC_]]".to_owned();
            }
            let default_label = raw_target
                .split_once(':')
                .map_or(raw_target, |(_, after)| after);
            let label = caps.get(2).map_or(default_label, |m| m.as_str().trim());
            let encoded = percent_encode_wiki_path(raw_target);
            format!("[{label}](https://fr.wikipedia.org/wiki/{encoded} \"Définition Wikipédia\")")
        })
        .into_owned()
}

fn wiki_slug(title: &str) -> String {
    title
        .trim()
        .replace(' ', "-")
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
        .collect()
}

fn percent_encode_wiki_path(target: &str) -> String {
    let replaced = target.replace(' ', "_");
    let mut out = String::with_capacity(replaced.len());
    for byte in replaced.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b':' | b'~' | b'/' => {
                out.push(char::from(*byte));
            }
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn replace_inline_spoilers(text: &str) -> String {
    static RE_INLINE_SPOILER: OnceLock<Regex> = OnceLock::new();
    let re = RE_INLINE_SPOILER
        .get_or_init(|| Regex::new(r"\|\|([^|\n]+?)\|\|").expect("valid inline spoiler regex"));
    re.replace_all(text, |caps: &regex::Captures<'_>| {
        format!(
            "<span class=\"spoiler\">{}</span>",
            escape_html_text(&caps[1])
        )
    })
    .into_owned()
}

fn build_sanitizer(nofollow: bool) -> Builder<'static> {
    let mut builder = Builder::default();
    builder.add_tags(&[
        "details",
        "summary",
        "figure",
        "figcaption",
        "mark",
        "del",
        "ins",
        "kbd",
        "abbr",
        "ruby",
        "rt",
        "rp",
        "time",
        "input",
    ]);
    builder.add_generic_attributes(&["id", "lang", "title"]);
    builder.add_tag_attributes("details", &["open"]);
    builder.add_tag_attributes("time", &["datetime"]);
    builder.add_tag_attributes("ol", &["start", "reversed"]);
    builder.add_tag_attributes("img", &["src", "alt", "title", "width", "height", "loading"]);
    builder.add_tag_attributes("input", &["type", "checked", "disabled"]);

    builder.add_url_schemes(&["xmpp", "irc", "ircs", "git", "ftp"]);

    if nofollow {
        builder.link_rel(Some("nofollow noopener noreferrer"));
    } else {
        builder.link_rel(Some("noopener noreferrer"));
    }

    let spoiler_classes: HashSet<&'static str> = ["spoiler", "spoiler-content"].into_iter().collect();
    builder.add_allowed_classes("div", spoiler_classes.clone());
    builder.add_allowed_classes("details", spoiler_classes.clone());
    builder.add_allowed_classes(
        "span",
        ["spoiler", "mathjax", "math-inline", "math-display"]
            .into_iter()
            .chain(PYGMENTS_CLASSES.iter().copied()),
    );
    builder.add_allowed_classes("h2", ["sommaire"]);
    builder.add_allowed_classes("ul", ["toc"]);
    builder.add_allowed_classes("img", ["mathjax"]);
    builder.add_allowed_classes("div", ["footnote-definition", "mathjax", "math-display"]);
    builder.add_allowed_classes("sup", ["footnote-reference"]);
    builder.add_allowed_classes("del", ["diff"]);
    builder.add_allowed_classes("ins", ["diff"]);

    let highlight_classes: Vec<&'static str> = HIGHLIGHT_LANG_CLASSES
        .iter()
        .copied()
        .chain(["highlight", "mathjax"])
        .collect();
    builder.add_allowed_classes("pre", highlight_classes.clone());
    builder.add_allowed_classes("code", highlight_classes);

    // Strip arbitrary classes on other elements while allowing known safe classes.
    let _ = HashMap::<&str, HashSet<&str>>::new();
    builder
}

const PYGMENTS_CLASSES: &[&str] = &[
    "hll", "c", "err", "k", "cm", "cp", "c1", "cs", "gd", "ge", "gr", "gh", "gi", "go", "gp", "gs",
    "gu", "gt", "kc", "kd", "kn", "kp", "kr", "kt", "m", "s", "na", "nb", "nc", "no", "nd", "ni",
    "ne", "nf", "nl", "nn", "nt", "nv", "ow", "w", "mf", "mh", "mi", "mo", "sb", "sc", "sd", "s2",
    "se", "sh", "si", "sx", "sr", "s1", "ss", "bp", "vc", "vg", "vi", "il", "py",
];

const HIGHLIGHT_LANG_CLASSES: &[&str] = &[
    "highlight-bash",
    "highlight-c",
    "highlight-cpp",
    "highlight-css",
    "highlight-diff",
    "highlight-go",
    "highlight-html",
    "highlight-java",
    "highlight-javascript",
    "highlight-js",
    "highlight-json",
    "highlight-latex",
    "highlight-lua",
    "highlight-markdown",
    "highlight-perl",
    "highlight-php",
    "highlight-python",
    "highlight-ruby",
    "highlight-rust",
    "highlight-sh",
    "highlight-shell",
    "highlight-sql",
    "highlight-tex",
    "highlight-toml",
    "highlight-typescript",
    "highlight-xml",
    "highlight-yaml",
    "language-bash",
    "language-c",
    "language-cpp",
    "language-css",
    "language-diff",
    "language-go",
    "language-html",
    "language-java",
    "language-javascript",
    "language-js",
    "language-json",
    "language-latex",
    "language-lua",
    "language-markdown",
    "language-perl",
    "language-php",
    "language-python",
    "language-ruby",
    "language-rust",
    "language-sh",
    "language-shell",
    "language-sql",
    "language-tex",
    "language-toml",
    "language-typescript",
    "language-xml",
    "language-yaml",
];

/// Autolinks bare `http(s)://` URLs inside HTML text nodes outside `<a>`, `<code>`, `<pre>`.
fn autolink_html(html: &str, nofollow: bool) -> String {
    static RE_URL: OnceLock<Regex> = OnceLock::new();
    let re = RE_URL
        .get_or_init(|| Regex::new(r#"https?://[^\s<>"')\]]+"#).expect("valid autolink regex"));

    let rel = if nofollow {
        "nofollow noopener noreferrer"
    } else {
        "noopener noreferrer"
    };

    let mut out = String::with_capacity(html.len());
    let mut skip_depth: usize = 0;
    let mut pos = 0;

    while pos < html.len() {
        if let Some(lt_rel) = html[pos..].find('<') {
            let text_chunk = &html[pos..pos + lt_rel];
            if !text_chunk.is_empty() {
                if skip_depth == 0 && (text_chunk.contains("http://") || text_chunk.contains("https://")) {
                    let linked = re.replace_all(text_chunk, |caps: &regex::Captures<'_>| {
                        let raw = &caps[0];
                        let trimmed = raw.trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '?'));
                        let suffix = &raw[trimmed.len()..];
                        format!("<a href=\"{trimmed}\" rel=\"{rel}\">{trimmed}</a>{suffix}")
                    });
                    out.push_str(&linked);
                } else {
                    out.push_str(text_chunk);
                }
            }

            let tag_start = pos + lt_rel;
            if let Some(gt_rel) = html[tag_start..].find('>') {
                let tag_end = tag_start + gt_rel + 1;
                let tag = &html[tag_start..tag_end];
                update_skip_depth(tag, &mut skip_depth);
                out.push_str(tag);
                pos = tag_end;
            } else {
                out.push_str(&html[tag_start..]);
                break;
            }
        } else {
            let text_chunk = &html[pos..];
            if skip_depth == 0 && (text_chunk.contains("http://") || text_chunk.contains("https://")) {
                let linked = re.replace_all(text_chunk, |caps: &regex::Captures<'_>| {
                    let raw = &caps[0];
                    let trimmed = raw.trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '?'));
                    let suffix = &raw[trimmed.len()..];
                    format!("<a href=\"{trimmed}\" rel=\"{rel}\">{trimmed}</a>{suffix}")
                });
                out.push_str(&linked);
            } else {
                out.push_str(text_chunk);
            }
            break;
        }
    }

    out
}

fn update_skip_depth(tag: &str, skip_depth: &mut usize) {
    let inner = tag.trim_start_matches('<').trim_end_matches('>').trim();
    if let Some(rest) = inner.strip_prefix('/') {
        let name = rest.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        if matches!(name.as_str(), "a" | "code" | "pre" | "svg") {
            *skip_depth = skip_depth.saturating_sub(1);
        }
    } else if !inner.ends_with('/') {
        let name = inner.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        if matches!(name.as_str(), "a" | "code" | "pre" | "svg") {
            *skip_depth += 1;
        }
    }
}

fn sanitize_svg_fragment(fragment: &str, tex: &str, display: bool) -> String {
    let lower = fragment.to_ascii_lowercase();
    if lower.contains("<script")
        || lower.contains("javascript:")
        || lower.contains("onload=")
        || lower.contains("onerror=")
        || lower.contains("onclick=")
    {
        return fallback_math_html(tex, display);
    }
    fragment.to_owned()
}

fn fallback_math_html(tex: &str, display: bool) -> String {
    let escaped = escape_html_text(tex);
    if display {
        format!("<div class=\"mathjax math-display\">$${escaped}$$</div>")
    } else {
        format!("<span class=\"mathjax math-inline\">${escaped}$</span>")
    }
}

fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_wiki_links_headings_and_autolinks() {
        let md = "# Titre\n\nVoir [[[aide-edition|aide]]] et [[Wikipédia]] puis https://linuxfr.org/.\n";
        let html = render(md, &PipelineContext::default());
        assert!(html.contains(r#"<h2 id="toc_0">Titre</h2>"#));
        assert!(html.contains(r#"href="/wiki/aide-edition""#));
        assert!(html.contains(r#"href="https://fr.wikipedia.org/wiki/Wikip%C3%A9dia""#));
        assert!(html.contains(r#"<a href="https://linuxfr.org/""#));
    }

    #[test]
    fn renders_spoilers_and_code_classes() {
        let md = "::: spoiler Attention\nTexte caché ||secret||\n:::\n\n```ruby\nputs 'hi'\n```";
        let html = render(md, &PipelineContext::default());
        assert!(html.contains(r#"<details class="spoiler"><summary>Attention</summary>"#));
        assert!(html.contains(r#"<span class="spoiler">secret</span>"#));
        assert!(html.contains(r#"<pre class="highlight highlight-ruby"><code class="language-ruby">"#));
    }

    #[test]
    fn strips_xss_and_applies_nofollow() {
        let md = "<script>alert(1)</script>[lien](https://example.com)";
        let html = render(md, &PipelineContext::for_comment(true));
        assert!(!html.contains("<script>"));
        assert!(html.contains("nofollow"));
    }

    #[test]
    fn generates_and_extracts_toc_and_ndm() {
        let md = "# Intro\n\n## Détails\n";
        let html = render(md, &PipelineContext::with_toc());
        assert!(html.contains(r#"<h2 class="sommaire" id="sommaire">Sommaire</h2>"#));
        assert!(html.contains(r#"<ul class="toc">"#));
        let toc = toc_for(&html);
        assert!(toc.contains(r##"href="#toc_0""##));
        assert_eq!(
            wikify_ndm("<p>N.D.M. : précision</p>"),
            r#"<p><abbr title="Note de la modération">N.&#x202f;D.&#x202f;M.&#xa0;:</abbr> précision</p>"#
        );
    }

    #[test]
    fn renders_math_via_custom_svgtex_hook() {
        struct MockHook;
        impl SvgtexHook for MockHook {
            fn render_math<'a>(
                &'a self,
                tex: &'a str,
                _display: bool,
            ) -> Pin<Box<dyn Future<Output = anyhow::Result<String>> + Send + 'a>> {
                Box::pin(async move { Ok(format!("<svg data-tex=\"{tex}\"></svg>")) })
            }
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let html = rt.block_on(render_with_hook(
            "Formule $\\oplus$ ici.",
            &PipelineContext::default(),
            &MockHook,
        ));
        assert!(html.contains(r#"<svg data-tex="\oplus"></svg>"#));
    }
}
