//! MiniJinja filters and functions porting LinuxFr's Rails view helpers and `french_rails`.
//!
//! Register with [`register_view_helpers`] inside `Application::configure().with_views(...)`:
//! ```no_run
//! use laravel::view::ViewConfig;
//!
//! fn views(config: &mut ViewConfig) {
//!     linuxfr::services::view_helpers::register_view_helpers(config);
//! }
//! ```

use laravel::time::civil::{Date, DateTime};
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ZonedDateTime};
use laravel::view::ViewConfig;
use laravel::view::minijinja::value::{Kwargs, Value, ValueKind};
use laravel::view::minijinja::{Environment, Error, ErrorKind};

use super::{diff, pipeline, truncator};

/// Full French month names (`french_rails` / Rails `fr` locale, 1-indexed via `- 1`).
pub const FRENCH_MONTHS: [&str; 12] = [
    "janvier",
    "février",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "août",
    "septembre",
    "octobre",
    "novembre",
    "décembre",
];

/// Abbreviated French month names (`french_rails` `abbr_month_names`).
pub const FRENCH_ABBR_MONTHS: [&str; 12] = [
    "jan.",
    "fév.",
    "mars",
    "avr.",
    "mai",
    "juin",
    "juil.",
    "août",
    "sept.",
    "oct.",
    "nov.",
    "déc.",
];

/// Full French weekday names starting on Sunday (`date.day_names` in Rails `fr`).
pub const FRENCH_DAYS: [&str; 7] = [
    "dimanche",
    "lundi",
    "mardi",
    "mercredi",
    "jeudi",
    "vendredi",
    "samedi",
];

/// Abbreviated French weekday names starting on Sunday (`date.abbr_day_names` in Rails `fr`).
pub const FRENCH_ABBR_DAYS: [&str; 7] = ["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."];

/// Configuration for URL-generating view helpers (`avatar_url`, `cc_url`, etc.).
#[derive(Debug, Clone)]
pub struct HelperConfig {
    pub my_public_url: String,
    pub img_public_url: String,
}

impl Default for HelperConfig {
    fn default() -> Self {
        Self {
            my_public_url: std::env::var("MY_PUBLIC_URL")
                .unwrap_or_else(|_| "https://linuxfr.org".to_owned()),
            img_public_url: std::env::var("IMG_PUBLIC_URL")
                .unwrap_or_else(|_| "https://img.linuxfr.org".to_owned()),
        }
    }
}

/// Registers all LinuxFr custom MiniJinja filters and functions on a [`ViewConfig`].
pub fn register_view_helpers(views: &mut ViewConfig) {
    register_view_helpers_with_config(views, HelperConfig::default());
}

/// Registers all LinuxFr custom MiniJinja filters and functions with explicit [`HelperConfig`].
pub fn register_view_helpers_with_config(views: &mut ViewConfig, config: HelperConfig) {
    views.minijinja(move |env| {
        configure_minijinja(env, &config);
    });
}

/// Registers all LinuxFr filters and functions directly onto a MiniJinja [`Environment`].
pub fn configure_minijinja(env: &mut Environment<'static>, config: &HelperConfig) {
    // French date / time formatting (matching `french_rails` and `config/initializers/time_formats.rb`)
    // Also override built-in `date` so `| date(format='...')` renders in French/Europe/Paris
    // and supports both positional and keyword `format`.
    env.add_filter("date", date_fr_filter);
    env.add_filter("date_fr", date_fr_filter);
    env.add_filter("posted_date", posted_date_filter);
    env.add_filter("norloge", norloge_filter);
    env.add_filter("date_pour_css", date_pour_css_filter);
    env.add_filter("time_ago_fr", time_ago_fr_filter);
    env.add_function("day_name", day_name_fn);

    // HTML / Markdown / Diff helpers
    env.add_filter("truncate_html", truncate_html_filter);
    env.add_filter("wikify", wikify_filter);
    env.add_filter("markdown", wikify_filter);
    env.add_function("htmldiff", htmldiff_fn);

    // French inflection & numeric helpers
    env.add_filter("pluralize_fr", pluralize_fr_filter);
    env.add_function("pluralize_fr", pluralize_fr_fn);
    env.add_filter("plural_word_fr", plural_word_fr_filter);
    env.add_filter("number_with_delimiter", number_with_delimiter_filter);
    env.add_function("number_with_delimiter", number_with_delimiter_fn);

    // User / Avatar / Content helpers
    let cfg_url = config.clone();
    env.add_filter("avatar_url", move |value: &Value| avatar_url_filter(value, &cfg_url));
    let cfg_fn = config.clone();
    env.add_function("avatar_url", move |value: &Value| avatar_url_filter(value, &cfg_fn));
    let cfg_img = config.clone();
    env.add_function("avatar_img", move |value: &Value, kwargs: Kwargs| {
        avatar_img_fn(value, kwargs, &cfg_img)
    });

    env.add_function("cc_url", cc_url_fn);
    env.add_filter("cc_url", cc_url_filter);
    env.add_filter("translate_content_type", translate_content_type_filter);
    env.add_filter("translate_to_content_type", translate_to_content_type_filter);
    env.add_filter("score_class", score_class_filter);
    env.add_filter("display_role", display_role_filter);
}

// ---------------------------------------------------------------------------
// French date formatting (`french_rails` + `time_formats.rb`)
// ---------------------------------------------------------------------------

/// Formats a `ZonedDateTime` using a strftime pattern or named LinuxFr format
/// (`"posted"`, `"norloge"`, `"norloge2"`, `"timestamp"`, `"short"`, `"long"`, `"default"`),
/// substituting French weekday and month names (`%A`, `%a`, `%B`, `%b`).
#[must_use]
pub fn format_date_fr(dt: &ZonedDateTime, format: Option<&str>) -> String {
    let pattern = match format.unwrap_or("posted") {
        "posted" => "%d %B %Y à %H:%M",
        "norloge" => "%H:%M:%S",
        "norloge2" => "%Y-%m-%d %H:%M:%S",
        "timestamp" => "%Y%m%d%H%M%S",
        "short" => "%d %b %H:%M",
        "long" => "%d %B %Y %H:%M",
        "default" => "%d %B %Y",
        custom => custom,
    };

    let year = dt.year();
    let month = usize::from((dt.month() as u8).saturating_sub(1)).min(11);
    let day = dt.day();
    let hour = dt.hour();
    let minute = dt.minute();
    let second = dt.second();
    let wday = usize::try_from(dt.weekday().to_sunday_zero_offset()).unwrap_or(0).min(6);

    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(spec) = chars.next() else {
            out.push('%');
            break;
        };
        let (no_pad, code) = if spec == '-' {
            match chars.next() {
                Some(c) => (true, c),
                None => {
                    out.push_str("%-");
                    break;
                }
            }
        } else {
            (false, spec)
        };

        match code {
            'Y' => out.push_str(&format!("{year:04}")),
            'y' => out.push_str(&format!("{:02}", year.rem_euclid(100))),
            'm' => {
                if no_pad {
                    out.push_str(&format!("{}", dt.month()));
                } else {
                    out.push_str(&format!("{:02}", dt.month()));
                }
            }
            'd' => {
                if no_pad {
                    out.push_str(&format!("{day}"));
                } else {
                    out.push_str(&format!("{day:02}"));
                }
            }
            'e' => out.push_str(&format!("{day:2}")),
            'H' => {
                if no_pad {
                    out.push_str(&format!("{hour}"));
                } else {
                    out.push_str(&format!("{hour:02}"));
                }
            }
            'M' => {
                if no_pad {
                    out.push_str(&format!("{minute}"));
                } else {
                    out.push_str(&format!("{minute:02}"));
                }
            }
            'S' => {
                if no_pad {
                    out.push_str(&format!("{second}"));
                } else {
                    out.push_str(&format!("{second:02}"));
                }
            }
            'B' => out.push_str(FRENCH_MONTHS[month]),
            'b' | 'h' => out.push_str(FRENCH_ABBR_MONTHS[month]),
            'A' => out.push_str(FRENCH_DAYS[wday]),
            'a' => out.push_str(FRENCH_ABBR_DAYS[wday]),
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

fn paris_timezone() -> TimeZone {
    TimeZone::get("Europe/Paris").unwrap_or(TimeZone::UTC)
}

fn read_zoned_date(value: &Value, filter: &str, zone: &TimeZone) -> Result<Option<ZonedDateTime>, Error> {
    if value.is_none() || value.is_undefined() {
        return Ok(None);
    }

    if value.kind() == ValueKind::Number {
        let secs = i64::try_from(value.clone())
            .map_err(|_| unreadable_date(filter, &value.to_string()))?;
        let ts = Timestamp::from_second(secs)
            .map_err(|_| unreadable_date(filter, &value.to_string()))?;
        return Ok(Some(ts.to_zoned_datetime(zone.clone())));
    }

    let Some(text) = value.as_str() else {
        return Err(unreadable_date(filter, &value.to_string()));
    };
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }

    if let Ok(ts) = text.parse::<Timestamp>() {
        return Ok(Some(ts.to_zoned_datetime(zone.clone())));
    }
    if let Ok(zoned) = text.parse::<ZonedDateTime>() {
        return Ok(Some(zoned.with_time_zone(zone.clone())));
    }
    if let Ok(dt) = text.parse::<DateTime>() {
        // Naive DB datetimes are UTC; convert via UTC Timestamp to target timezone.
        let utc_zoned = dt
            .to_zoned_datetime(TimeZone::UTC)
            .map_err(|_| unreadable_date(filter, text))?;
        return Ok(Some(utc_zoned.with_time_zone(zone.clone())));
    }
    if let Ok(d) = text.parse::<Date>() {
        return d
            .to_zoned_datetime(zone.clone())
            .map(Some)
            .map_err(|_| unreadable_date(filter, text));
    }

    Err(unreadable_date(filter, text))
}

fn unreadable_date(filter: &str, value: &str) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!("`{filter}` ne peut pas interpréter `{value}` comme une date"),
    )
}

#[expect(clippy::needless_pass_by_value)]
fn date_fr_filter(value: &Value, format: Option<&str>, kwargs: Kwargs) -> Result<Value, Error> {
    let kw_format: Option<&str> = kwargs.get("format")?;
    let tz_name: Option<&str> = kwargs.get("tz")?;
    kwargs.assert_all_used()?;

    let zone = match tz_name {
        Some(name) => TimeZone::get(name).map_err(|_| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("fuseau horaire inconnu `{name}`"),
            )
        })?,
        None => paris_timezone(),
    };

    let Some(dt) = read_zoned_date(value, "date_fr", &zone)? else {
        return Ok(Value::from(""));
    };
    Ok(Value::from(format_date_fr(&dt, format.or(kw_format))))
}

fn posted_date_filter(value: &Value) -> Result<Value, Error> {
    let Some(dt) = read_zoned_date(value, "posted_date", &paris_timezone())? else {
        return Ok(Value::from(""));
    };
    Ok(Value::from(format_date_fr(&dt, Some("posted"))))
}

#[expect(clippy::needless_pass_by_value)]
fn norloge_filter(value: &Value, kwargs: Kwargs) -> Result<Value, Error> {
    let full: Option<bool> = kwargs.get("full")?;
    kwargs.assert_all_used()?;
    let Some(dt) = read_zoned_date(value, "norloge", &paris_timezone())? else {
        return Ok(Value::from(""));
    };
    let fmt = if full.unwrap_or(false) {
        "norloge2"
    } else {
        "norloge"
    };
    Ok(Value::from(format_date_fr(&dt, Some(fmt))))
}

/// Renders the `<div class="jour">..</div><div class="mois">..</div><div class="annee">..</div>`
/// markup matching `NodeHelper#date_pour_css`.
fn date_pour_css_filter(value: &Value) -> Result<Value, Error> {
    let dt = match read_zoned_date(value, "date_pour_css", &paris_timezone())? {
        Some(dt) => dt,
        None => Timestamp::now().to_zoned_datetime(paris_timezone()),
    };
    let month = usize::from((dt.month() as u8).saturating_sub(1)).min(11);
    let html = format!(
        r#"<div class="jour">{}</div><div class="mois">{}</div><div class="annee">{}</div>"#,
        dt.day(),
        FRENCH_ABBR_MONTHS[month],
        dt.year()
    );
    Ok(Value::from_safe_string(html))
}

fn time_ago_fr_filter(value: &Value) -> Result<Value, Error> {
    let Some(dt) = read_zoned_date(value, "time_ago_fr", &TimeZone::UTC)? else {
        return Ok(Value::from(""));
    };
    let now_ts = Timestamp::now().as_second();
    let then_ts = dt.timestamp().as_second();
    let diff_secs = now_ts.saturating_sub(then_ts);

    let label = if diff_secs < 60 {
        "à l’instant".to_owned()
    } else if diff_secs < 3600 {
        let mins = diff_secs / 60;
        format!("il y a {}", pluralize_fr_num(mins as f64, "minute", None))
    } else if diff_secs < 86_400 {
        let hours = diff_secs / 3600;
        format!("il y a {}", pluralize_fr_num(hours as f64, "heure", None))
    } else if diff_secs < 30 * 86_400 {
        let days = diff_secs / 86_400;
        format!("il y a {}", pluralize_fr_num(days as f64, "jour", None))
    } else if diff_secs < 365 * 86_400 {
        let months = diff_secs / (30 * 86_400);
        format!("il y a {months} mois")
    } else {
        let years = diff_secs / (365 * 86_400);
        format!("il y a {}", pluralize_fr_num(years as f64, "an", None))
    };

    Ok(Value::from(label))
}

fn day_name_fn(index: usize) -> Result<Value, Error> {
    FRENCH_DAYS
        .get(index)
        .map(|&name| Value::from(name))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("`day_name`: index {index} hors limites (0..=6)"),
            )
        })
}

// ---------------------------------------------------------------------------
// HTML / Markdown / Diff filters
// ---------------------------------------------------------------------------

fn truncate_html_filter(value: &Value, max: Option<usize>, ellipsis: Option<&str>) -> Value {
    let html = value.as_str().unwrap_or("");
    let limit = max.unwrap_or(80);
    let opts = truncator::TruncateOptions {
        ellipsis: ellipsis.unwrap_or("[...](suite)").to_owned(),
        ..truncator::TruncateOptions::default()
    };
    let out = truncator::truncate(html, limit, Some(opts));
    Value::from_safe_string(out)
}

#[expect(clippy::needless_pass_by_value)]
fn wikify_filter(value: &Value, kwargs: Kwargs) -> Result<Value, Error> {
    let nofollow: Option<bool> = kwargs.get("nofollow")?;
    let toc: Option<bool> = kwargs.get("toc")?;
    kwargs.assert_all_used()?;

    let md = value.as_str().unwrap_or("");
    let mut ctx = pipeline::PipelineContext::default();
    ctx.nofollow = nofollow.unwrap_or(false);
    ctx.enable_toc = toc.unwrap_or(false);
    let html = pipeline::render(md, &ctx);
    Ok(Value::from_safe_string(html))
}

fn htmldiff_fn(was: Option<&str>, new: Option<&str>) -> Value {
    Value::from_safe_string(diff::htmldiff(was, new))
}

// ---------------------------------------------------------------------------
// French pluralization & numeric delimiters (`french_rails`)
// ---------------------------------------------------------------------------

/// French pluralization matching `french_rails`:
/// singular for `0` and `1` (strictly `< 2` in magnitude), plural starting at `2`.
#[must_use]
pub fn pluralize_fr_word<'a>(count: f64, singular: &'a str, plural: Option<&'a str>) -> String {
    let use_plural = count.abs() >= 2.0;
    if use_plural {
        if let Some(p) = plural {
            p.to_owned()
        } else if singular.ends_with('s') || singular.ends_with('x') || singular.ends_with('z') {
            singular.to_owned()
        } else {
            format!("{singular}s")
        }
    } else {
        singular.to_owned()
    }
}

/// Formats `"{count} {word}"` using French pluralization rules.
#[must_use]
pub fn pluralize_fr_num(count: f64, singular: &str, plural: Option<&str>) -> String {
    let word = pluralize_fr_word(count, singular, plural);
    if (count.fract()).abs() < f64::EPSILON {
        format!("{} {word}", count as i64)
    } else {
        let formatted = format!("{count:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .replace('.', ",");
        format!("{formatted} {word}")
    }
}

fn value_to_f64(value: &Value) -> Option<f64> {
    if let Ok(i) = i64::try_from(value.clone()) {
        return Some(i as f64);
    }
    if let Ok(f) = f64::try_from(value.clone()) {
        return Some(f);
    }
    value.as_str().and_then(|s| s.trim().parse::<f64>().ok())
}

fn pluralize_fr_filter(value: &Value, singular: &str, plural: Option<&str>) -> Result<Value, Error> {
    let count = value_to_f64(value).unwrap_or(0.0);
    Ok(Value::from(pluralize_fr_num(count, singular, plural)))
}

fn pluralize_fr_fn(count: &Value, singular: &str, plural: Option<&str>) -> Result<Value, Error> {
    let n = value_to_f64(count).unwrap_or(0.0);
    Ok(Value::from(pluralize_fr_num(n, singular, plural)))
}

fn plural_word_fr_filter(value: &Value, count: &Value, plural: Option<&str>) -> Result<Value, Error> {
    let singular = value.as_str().unwrap_or("");
    let n = value_to_f64(count).unwrap_or(0.0);
    Ok(Value::from(pluralize_fr_word(n, singular, plural)))
}

/// Formats a number with French thousands delimiter (`\u{00a0}`) and decimal comma (`,`),
/// matching `number_with_delimiter` under `french_rails`.
#[must_use]
pub fn format_number_with_delimiter(raw: &str, delimiter: &str, separator: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let (sign, unsigned) = if let Some(rest) = trimmed.strip_prefix('-') {
        ("-", rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        ("", rest)
    } else {
        ("", trimmed)
    };

    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (unsigned, None),
    };

    let bytes = int_part.as_bytes();
    let len = bytes.len();
    let mut grouped = String::with_capacity(len + len / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (len - idx) % 3 == 0 {
            grouped.push_str(delimiter);
        }
        grouped.push(char::from(b));
    }

    match frac_part {
        Some(f) if !f.is_empty() => format!("{sign}{grouped}{separator}{f}"),
        _ => format!("{sign}{grouped}"),
    }
}

#[expect(clippy::needless_pass_by_value)]
fn number_with_delimiter_filter(value: &Value, kwargs: Kwargs) -> Result<Value, Error> {
    let delimiter: Option<&str> = kwargs.get("delimiter")?;
    let separator: Option<&str> = kwargs.get("separator")?;
    kwargs.assert_all_used()?;

    if value.is_none() || value.is_undefined() {
        return Ok(Value::from(""));
    }
    let raw = value.to_string();
    Ok(Value::from(format_number_with_delimiter(
        &raw,
        delimiter.unwrap_or("\u{00a0}"),
        separator.unwrap_or(","),
    )))
}

#[expect(clippy::needless_pass_by_value)]
fn number_with_delimiter_fn(value: &Value, kwargs: Kwargs) -> Result<Value, Error> {
    number_with_delimiter_filter(value, kwargs)
}

// ---------------------------------------------------------------------------
// Avatar & content metadata helpers
// ---------------------------------------------------------------------------

/// Computes a user's avatar URL matching `User#avatar_url` and `AvatarUploader`:
/// - Uploaded `avatar`: `"{img_public_url}/avatars/{p3}/{p2}/{p1}/{avatar}"` where `%09d` id is split in 3-digit reversed chunks
/// - Otherwise `custom_avatar_url` if non-empty
/// - Otherwise `"{my_public_url}/images/default-avatar.svg"`
#[must_use]
pub fn compute_avatar_url(
    user_id: i32,
    avatar: Option<&str>,
    custom_avatar_url: Option<&str>,
    config: &HelperConfig,
) -> String {
    if let Some(filename) = avatar.map(str::trim).filter(|s| !s.is_empty()) {
        let padded = format!("{:09}", user_id.max(0));
        let p1 = &padded[0..3];
        let p2 = &padded[3..6];
        let p3 = &padded[6..9];
        return format!(
            "{}/avatars/{p3}/{p2}/{p1}/{filename}",
            config.img_public_url.trim_end_matches('/')
        );
    }

    if let Some(custom) = custom_avatar_url.map(str::trim).filter(|s| !s.is_empty()) {
        return custom.to_owned();
    }

    format!(
        "{}/images/default-avatar.svg",
        config.my_public_url.trim_end_matches('/')
    )
}

fn extract_avatar_url(value: &Value, config: &HelperConfig) -> String {
    let user_id = value
        .get_attr("id")
        .ok()
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    let avatar = value
        .get_attr("avatar")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned));
    let custom = value
        .get_attr("custom_avatar_url")
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned));

    compute_avatar_url(user_id, avatar.as_deref(), custom.as_deref(), config)
}

fn avatar_url_filter(value: &Value, config: &HelperConfig) -> Value {
    if value.is_none() || value.is_undefined() {
        return Value::from(compute_avatar_url(0, None, None, config));
    }
    Value::from(extract_avatar_url(value, config))
}

#[expect(clippy::needless_pass_by_value)]
fn avatar_img_fn(value: &Value, kwargs: Kwargs, config: &HelperConfig) -> Result<Value, Error> {
    let mini: Option<bool> = kwargs.get("mini")?;
    let hide_avatar: Option<bool> = kwargs.get("hide")?;
    kwargs.assert_all_used()?;

    if value.is_none() || value.is_undefined() || hide_avatar.unwrap_or(false) {
        return Ok(Value::from_safe_string(String::new()));
    }
    let url = extract_avatar_url(value, config);
    let size = if mini.unwrap_or(false) { 32 } else { 64 };
    let escaped_url = url
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let html = format!(
        r#"<img class="avatar" alt="" width="{size}" height="{size}" loading="lazy" src="{escaped_url}" />"#
    );
    Ok(Value::from_safe_string(html))
}

/// Creative Commons BY-SA deed URL matching `NodeHelper#cc_url`.
#[must_use]
pub fn cc_url_for_year(year: i32) -> &'static str {
    if year < 2014 {
        "http://creativecommons.org/licenses/by-sa/3.0/deed.fr"
    } else {
        "http://creativecommons.org/licenses/by-sa/4.0/deed.fr"
    }
}

fn cc_url_fn(value: &Value) -> Result<Value, Error> {
    if let Ok(year) = i32::try_from(value.clone()) {
        return Ok(Value::from(cc_url_for_year(year)));
    }
    let dt = read_zoned_date(value, "cc_url", &paris_timezone())?
        .unwrap_or_else(|| Timestamp::now().to_zoned_datetime(paris_timezone()));
    Ok(Value::from(cc_url_for_year(i32::from(dt.year()))))
}

fn cc_url_filter(value: &Value) -> Result<Value, Error> {
    cc_url_fn(value)
}

fn translate_content_type_filter(value: &Value) -> Value {
    let raw = value.as_str().unwrap_or("").to_ascii_lowercase();
    let label = match raw.as_str() {
        "account" => "compte",
        "banner" => "bannière",
        "bookmark" => "lien",
        "category" => "catégorie",
        "comment" => "commentaire",
        "content" => "contenu",
        "diary" => "journal",
        "forum" => "forum",
        "friend_site" => "site ami",
        "link" => "lien",
        "news" => "dépêche",
        "node" => "nœud",
        "page" => "page",
        "paragraph" => "paragraphe",
        "poll" => "sondage",
        "poll_answer" => "réponse",
        "post" => "entrée de forum",
        "response" => "réponse",
        "section" => "section",
        "tracker" => "entrée du suivi",
        "user" => "utilisateur",
        "wikipage" | "wiki_page" => "page de wiki",
        "wikiversion" | "wiki_version" => "version",
        _ => return value.clone(),
    };
    Value::from(label)
}

fn translate_to_content_type_filter(value: &Value) -> Value {
    let raw = value.as_str().unwrap_or("").to_ascii_lowercase();
    let label = match raw.as_str() {
        "account" => "au compte",
        "banner" => "à la bannière",
        "bookmark" => "au lien",
        "category" => "à la catégorie",
        "comment" => "au commentaire",
        "content" => "au contenu",
        "diary" => "au journal",
        "forum" => "au forum",
        "friend_site" => "au site ami",
        "link" => "au lien",
        "news" => "à la dépêche",
        "node" => "au nœud",
        "page" => "à la page",
        "paragraph" => "au paragraphe",
        "poll" => "au sondage",
        "poll_answer" => "à la réponse",
        "post" => "au message",
        "response" => "à la réponse",
        "section" => "à la section",
        "tracker" => "à l’entrée du suivi",
        "user" => "à l’utilisateur",
        "wikipage" | "wiki_page" => "à la page de wiki",
        "wikiversion" | "wiki_version" => "à la version",
        _ => return value.clone(),
    };
    Value::from(label)
}

fn score_class_filter(value: &Value) -> Value {
    let score = i32::try_from(value.clone()).unwrap_or(0);
    let clamped = (score / 5).clamp(-10, 10);
    Value::from(format!("score{clamped}"))
}

fn display_role_filter(value: &Value, has_contents: Option<bool>) -> Value {
    let role_str = value.as_str().unwrap_or("visitor");
    let role = super::auth::AccountRole::parse(role_str);
    Value::from(role.display_fr(has_contents.unwrap_or(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn french_pluralization_treats_zero_and_one_as_singular() {
        assert_eq!(pluralize_fr_num(0.0, "commentaire", None), "0 commentaire");
        assert_eq!(pluralize_fr_num(1.0, "commentaire", None), "1 commentaire");
        assert_eq!(pluralize_fr_num(2.0, "commentaire", None), "2 commentaires");
        assert_eq!(
            pluralize_fr_num(3.0, "journal", Some("journaux")),
            "3 journaux"
        );
    }

    #[test]
    fn delimiter_and_avatar_url_match_linuxfr() {
        assert_eq!(
            format_number_with_delimiter("1234567.89", "\u{00a0}", ","),
            "1\u{00a0}234\u{00a0}567,89"
        );
        let cfg = HelperConfig {
            my_public_url: "https://linuxfr.org".to_owned(),
            img_public_url: "https://img.linuxfr.org".to_owned(),
        };
        assert_eq!(
            compute_avatar_url(42, Some("avatar.png"), None, &cfg),
            "https://img.linuxfr.org/avatars/042/000/000/avatar.png"
        );
        assert_eq!(
            compute_avatar_url(42, None, None, &cfg),
            "https://linuxfr.org/images/default-avatar.svg"
        );
    }

    #[test]
    fn french_date_formatting_works() {
        let ts: Timestamp = "2026-07-14T12:30:00Z".parse().unwrap();
        let zdt = ts.to_zoned_datetime(TimeZone::get("Europe/Paris").unwrap());
        assert_eq!(
            format_date_fr(&zdt, Some("posted")),
            "14 juillet 2026 à 14:30"
        );
        assert_eq!(format_date_fr(&zdt, Some("norloge")), "14:30:00");
    }

    #[test]
    fn minijinja_environment_renders_custom_helpers() {
        let mut env = Environment::new();
        configure_minijinja(&mut env, &HelperConfig::default());
        env.add_template(
            "test",
            "{{ count|pluralize_fr('journal', 'journaux') }} | {{ big|number_with_delimiter }} | {{ body|truncate_html(2) }} | {{ day_name(1) }}",
        )
        .unwrap();
        let tmpl = env.get_template("test").unwrap();
        let ctx = Value::from_iter([
            ("count", Value::from(3)),
            ("big", Value::from(12345)),
            ("body", Value::from("<p>Un deux trois quatre</p>")),
        ]);
        let rendered = tmpl.render(ctx).unwrap();
        assert_eq!(
            rendered,
            "3 journaux | 12\u{00a0}345 | <p>Un deux [...](suite)</p> | lundi"
        );
    }

    fn collect_view_templates(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                collect_view_templates(&path, root, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("html") {
                let rel = path.strip_prefix(root).unwrap();
                let name = rel
                    .to_string_lossy()
                    .trim_end_matches(".html")
                    .replace(std::path::MAIN_SEPARATOR, ".");
                let src = std::fs::read_to_string(&path).unwrap();
                out.push((name, src));
            }
        }
    }

    #[test]
    fn all_views_parse_and_smoke_render() {
        use laravel::view::minijinja::UndefinedBehavior;

        let views_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/views");
        let mut loaded = Vec::new();
        collect_view_templates(&views_root, &views_root, &mut loaded);
        assert_eq!(loaded.len(), 286, "expected 286 HTML templates in resources/views");

        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::SemiStrict);
        env.add_filter("for_humans", |value: &Value| value.clone());
        env.add_function("csrf_token", || "test-csrf-token");
        env.add_function("csrf_field", || {
            Value::from_safe_string(
                r#"<input type="hidden" name="_token" value="test-csrf-token" autocomplete="off">"#.to_owned(),
            )
        });
        env.add_function("old", |_name: &str, default: Option<Value>| default.unwrap_or(Value::from("")));
        env.add_function("error", |_name: &str| Value::from(()));
        env.add_function("url", |path: &str| format!("https://linuxfr.org{path}"));
        env.add_function("route", |name: &str| format!("/{name}"));
        configure_minijinja(&mut env, &HelperConfig::default());

        for (name, src) in &loaded {
            env.add_template_owned(name.clone(), src.clone())
                .unwrap_or_else(|e| panic!("failed to parse template `{name}`: {e}"));
        }

        let base_ctx = serde_json::json!({
            "titles": ["Accueil", "LinuxFr.org"],
            "description": "LinuxFr.org",
            "keywords": ["Linux", "Libre"],
            "feeds": [],
            "links": [],
            "dont_index": false,
            "body_attr": { "class": "logged", "id": "home" },
            "current_account": {
                "id": 1,
                "login": "tux",
                "nb_votes": 5,
                "has_answers": false,
                "amr": true,
                "editor": true,
                "admin": true,
                "board_in_sidebar": false,
                "hide_avatar": false,
                "hide_signature": false,
                "stylesheet_url": "/assets/application.css",
                "user": { "id": 1, "name": "Tux", "slug": "tux", "avatar_url": "/images/default-avatar.svg" }
            },
            "current_user": { "id": 1, "name": "Tux", "slug": "tux", "avatar_url": "/images/default-avatar.svg" },
            "logo_image": "/images/logos/Logo.png",
            "last_comments": [],
            "popular_tags": [],
            "friend_sites": [],
            "flash": {},
            "public_url": "https://linuxfr.org",
            "controller_name": "home",
            "action_name": "index",
            "current_path": "/",
            "order": "created_at",
            "now": "2026-07-14T12:30:00Z",
            "nodes": [],
            "ppp": null,
            "banner": null,
            "polls": [],
            "sections": [],
            "redaction_count": 2,
            "moderation_count": 1,
            "pagination": { "page": 1, "total_pages": 1, "total": 0, "base_url": "/" }
        });

        // 1. home.index (extends layouts.application)
        let home_html = env.get_template("home.index").unwrap().render(&base_ctx).unwrap();
        assert!(home_html.contains("<!DOCTYPE html>"));
        assert!(home_html.contains("Faites vivre LinuxFr.org"));
        assert!(home_html.contains("/compte/deconnexion"));
        assert!(home_html.contains("/stylesheet/modifier"));

        // 2. comments._comment (verifies French date filter with keyword `format=...`)
        let comment_ctx = serde_json::json!({
            "current_account": base_ctx["current_account"],
            "current_user": base_ctx["current_user"],
            "public_url": "https://linuxfr.org",
            "comment": {
                "id": 99,
                "node_id": 10,
                "parent_id": null,
                "root": true,
                "title": "Re: Test",
                "body": "<p>Bonjour</p>",
                "content_type": "News",
                "score": 5,
                "bound_score": 5,
                "nb_votes_for": 5,
                "nb_votes_against": 0,
                "created_at": "2026-07-14T12:00:00Z",
                "updated_at": "2026-07-14T12:30:00Z",
                "posted_at_formatted": "14 juillet 2026 à 14:00",
                "user": { "id": 1, "name": "Tux", "slug": "tux", "avatar_url": "/images/default-avatar.svg", "karma": 20 },
                "content": { "id": 1, "type": "News", "slug": "une-depeche", "title": "Une dépêche", "too_old_for_comments": false },
                "can_update": true,
                "can_vote": true
            }
        });
        let comment_html = env.get_template("comments._comment").unwrap().render(&comment_ctx).unwrap();
        assert!(comment_html.contains("14 juillet 2026 à 14:30"), "got: {comment_html}");
        assert!(comment_html.contains("/nodes/10/comments/99/relevance/for"));

        // 3. news.show
        let news_ctx = serde_json::json!({
            "titles": ["Une dépêche", "LinuxFr.org"],
            "description": "Une dépêche",
            "keywords": [],
            "feeds": [],
            "links": [],
            "dont_index": false,
            "body_attr": { "class": "", "id": "" },
            "current_account": base_ctx["current_account"],
            "current_user": base_ctx["current_user"],
            "logo_image": "/images/logos/Logo.png",
            "last_comments": [],
            "popular_tags": [],
            "friend_sites": [],
            "flash": {},
            "public_url": "https://linuxfr.org",
            "controller_name": "news",
            "action_name": "show",
            "current_path": "/news/une-depeche",
            "news": {
                "id": 1,
                "type": "News",
                "slug": "une-depeche",
                "title": "Une dépêche",
                "body": "<p>Corps</p>",
                "second_part": "",
                "created_at": "2026-07-14T12:00:00Z",
                "posted_at_formatted": "14 juillet 2026 à 14:00",
                "links": [],
                "section": { "id": 1, "slug": "linuxfr", "title": "LinuxFr", "image": "/images/sections/1.png" },
                "node": {
                    "id": 10,
                    "score": 10,
                    "interest": 5,
                    "comments_count": 0,
                    "popular_tags": [],
                    "tags": [],
                    "threads": [],
                    "too_old_for_comments": false,
                    "created_at": "2026-07-14T12:00:00Z"
                }
            }
        });
        let news_html = env.get_template("news.show").unwrap().render(&news_ctx).unwrap();
        assert!(news_html.contains("<main id=\"contents\" role=\"main\">"));
        assert!(news_html.contains("/nodes/10/comments.atom"));

        // 4. boards.show
        let boards_ctx = serde_json::json!({
            "titles": ["Tribune", "LinuxFr.org"],
            "description": "Tribune",
            "keywords": [],
            "feeds": [],
            "links": [],
            "dont_index": false,
            "body_attr": { "class": "", "id": "" },
            "current_account": null,
            "logo_image": "/images/logos/Logo.png",
            "last_comments": [],
            "popular_tags": [],
            "friend_sites": [],
            "flash": {},
            "public_url": "https://linuxfr.org",
            "controller_name": "boards",
            "action_name": "show",
            "current_path": "/board",
            "boards": [],
            "board_chan": "boards/free",
            "board_object_type": "free",
            "board_object_id": "",
            "board_free_type": "free"
        });
        let boards_html = env.get_template("boards.show").unwrap().render(&boards_ctx).unwrap();
        assert!(boards_html.contains("id=\"main_board\""));
        assert!(boards_html.contains("/board/index.xml"));

        // 5. redaction.news.show
        let mut redac_ctx = base_ctx.clone();
        let redac_obj = redac_ctx.as_object_mut().unwrap();
        redac_obj.insert("titles".into(), serde_json::json!(["Brouillon", "LinuxFr.org"]));
        redac_obj.insert("controller_name".into(), serde_json::json!("redaction/news"));
        redac_obj.insert("action_name".into(), serde_json::json!("show"));
        redac_obj.insert("current_path".into(), serde_json::json!("/redaction/news/brouillon"));
        redac_obj.insert("boards".into(), serde_json::json!([]));
        redac_obj.insert("board_chan".into(), serde_json::json!("boards/news/1"));
        redac_obj.insert("board_object_type".into(), serde_json::json!("News"));
        redac_obj.insert("board_object_id".into(), serde_json::json!(1));
        redac_obj.insert("board_free_type".into(), serde_json::json!("free"));
        redac_obj.insert(
            "news".into(),
            serde_json::json!({
                "id": 1,
                "slug": "brouillon",
                "title": "Brouillon",
                "state": "draft",
                "author_name": "Tux",
                "created_at": "2026-07-14T12:00:00Z",
                "posted_at_formatted": "14 juillet 2026 à 14:00",
                "links": [],
                "paragraphs": [],
                "paragraphs_in_first_part": [],
                "paragraphs_in_second_part": [],
                "second_part_toc": "",
                "urgent": false,
                "can_erase": true,
                "can_followup": true,
                "submitted_by_current": true,
                "section": { "id": 1, "slug": "linuxfr", "title": "LinuxFr", "image": "/images/sections/1.png" },
                "node": { "id": 10, "tags": [], "popular_tags": [], "score": 0, "created_at": "2026-07-14T12:00:00Z" }
            }),
        );
        let redac_html = env.get_template("redaction.news.show").unwrap().render(&redac_ctx).unwrap();
        assert!(redac_html.contains("/redaction/news/brouillon/reorganize"));
        assert!(redac_html.contains("/redaction/news/brouillon/submit"));

        // 6. statistics.tags (verifies `now | default('') | date(format=...)` with empty string!)
        let stats_ctx = serde_json::json!({
            "titles": ["Stats", "LinuxFr.org"],
            "description": "Stats",
            "keywords": [],
            "feeds": [],
            "links": [],
            "dont_index": false,
            "body_attr": { "class": "", "id": "" },
            "current_account": null,
            "logo_image": "/images/logos/Logo.png",
            "last_comments": [],
            "popular_tags": [],
            "friend_sites": [],
            "flash": {},
            "public_url": "https://linuxfr.org",
            "controller_name": "statistics",
            "action_name": "tags",
            "current_path": "/statistiques/tags",
            "now": "",
            "contents": { "contents": { "Diary": 0, "News": 0, "Post": 0, "Poll": 0, "Tracker": 0, "WikiPage": 0, "Bookmark": 0 } },
            "stats": {
                "tags": 0,
                "public_tags": 0,
                "avg_taggings_count_1": 0,
                "avg_taggings_count_0": 0,
                "max_taggings_count_1": 0,
                "max_taggings_count_0": 0,
                "taggings": { "Total": 0 },
                "taggings_by_year": {},
                "taggings_by_year_max": 1,
                "taggings_by_month": {},
                "taggings_by_month_max": 1,
                "taggings_by_day": [],
                "taggings_by_day_max": 1
            }
        });
        let stats_html = env.get_template("statistics.tags").unwrap().render(&stats_ctx).unwrap();
        assert!(stats_html.contains("Statistiques mises à jour le"));
    }
}
