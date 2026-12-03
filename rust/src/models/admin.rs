use laravel::model::model;
use laravel::time::Timestamp;
use regex::Regex;
use std::sync::LazyLock;

/// Site-wide announcement banner (`banners` table).
#[model(table = "banners")]
pub struct Banner {
    pub id: i32,
    pub title: Option<String>,
    pub content: Option<String>,
    #[default]
    pub active: Option<bool>,
}

impl Banner {
    pub const REDIS_LIST_KEY: &'static str = "banners";

    /// Returns active banners.
    pub async fn active_list() -> laravel::Result<Vec<Self>> {
        Self::query().filter(Self::active.eq(Some(true))).get().await
    }
}

/// Partner / friend website displayed in the footer (`friend_sites` table).
#[model(table = "friend_sites")]
pub struct FriendSite {
    pub id: i32,
    pub title: Option<String>,
    pub url: Option<String>,
    pub position: Option<i32>,
}

impl FriendSite {
    /// Returns all friend sites ordered by ascending `position`.
    pub async fn ordered() -> laravel::Result<Vec<Self>> {
        Self::query().order_by(Self::position.asc()).get().await
    }
}

/// Static CMS page (`pages` table).
#[model(table = "pages", route_key = "slug")]
pub struct Page {
    pub id: i32,
    pub slug: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// Canned moderation response template used when refusing news (`responses` table).
#[model(table = "responses")]
pub struct Response {
    pub id: i32,
    pub title: String,
    pub content: Option<String>,
}

/// URI normalization and validation helpers ported from `app/validators/uri_validator.rb`.
pub struct UriValidator;

static SCHEME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([a-zA-Z][a-zA-Z0-9+.\-]*):").expect("valid scheme regex"));

impl UriValidator {
    /// Mirrors `UriValidator.before_validation`: trims input, encodes extra `#` in fragments, and
    /// prepends `default_scheme` when no scheme/host is present.
    #[must_use]
    pub fn before_validation(raw: Option<&str>, default_scheme: Option<&str>) -> Option<String> {
        let trimmed = raw?.trim();
        if trimmed.is_empty() {
            return None;
        }

        let mut normalized = if trimmed.matches('#').count() > 1 {
            let mut parts = trimmed.split('#');
            let base = parts.next().unwrap_or_default();
            let rest: Vec<&str> = parts.collect();
            format!("{base}#{}", rest.join("%23"))
        } else {
            trimmed.to_owned()
        };

        if let Some(scheme) = default_scheme
            && !scheme.is_empty()
            && !normalized.starts_with("//")
            && !SCHEME_RE.is_match(&normalized)
        {
            normalized = format!("{scheme}{normalized}");
        }

        Some(normalized)
    }

    /// Mirrors `UriValidator.after_validation`: decodes `%23` back to `#` in the URI fragment.
    #[must_use]
    pub fn after_validation(raw: Option<&str>) -> Option<String> {
        let value = raw?;
        if let Some((base, frag)) = value.split_once('#')
            && !frag.contains('#')
        {
            return Some(format!("{base}#{}", frag.replace("%23", "#")));
        }
        Some(value.to_owned())
    }

    /// Checks whether `value` is a valid URI according to `allowed_protocols` and `my_domain`.
    #[must_use]
    pub fn is_valid(value: &str, allowed_protocols: Option<&[&str]>, my_domain: &str) -> bool {
        if value.is_empty() {
            return true;
        }
        if value.contains(char::is_whitespace) {
            return false;
        }

        if let Some(rest) = value.strip_prefix("//") {
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            if allowed_protocols.is_some() {
                return false;
            }
            return host == my_domain;
        }

        let Some(captures) = SCHEME_RE.captures(value) else {
            return false;
        };
        let scheme = captures.get(1).map_or("", |m| m.as_str()).to_ascii_lowercase();
        if let Some(protocols) = allowed_protocols {
            return protocols.iter().any(|p| p.eq_ignore_ascii_case(&scheme));
        }

        let after_scheme = &value[captures.get(0).map_or(0, |m| m.end())..];
        let Some(after_slashes) = after_scheme.strip_prefix("//") else {
            return false;
        };
        let host = after_slashes.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty()
    }
}

/// Proxy image metadata helpers (`app/models/image.rb`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageProxy {
    pub link: String,
    pub title: String,
    pub alt_text: String,
    pub blocked: bool,
}

impl ImageProxy {
    pub const LATEST_KEY: &'static str = "img/latest";
    pub const NB_IMG_IN_LATEST: isize = 100;
    pub const BLOCKED_KEY: &'static str = "img/blocked";
    pub const E403_PATH: &'static str = "/images/403.png";

    /// Returns whether `link` targets an internal or relative host.
    #[must_use]
    pub fn is_internal(&self, my_domain: &str, img_domain: &str) -> bool {
        let Some(host) = extract_host(&self.link) else {
            return true;
        };
        host == my_domain || host == img_domain
    }

    /// Returns whether `link` targets an RFC1918/loopback/link-local IPv4 host.
    #[must_use]
    pub fn is_blacklisted(&self) -> bool {
        let Some(host) = extract_host(&self.link) else {
            return false;
        };
        let host_only = host.split(':').next().unwrap_or(host);
        host_only.starts_with("10.")
            || host_only.starts_with("127.")
            || host_only.starts_with("169.254.")
            || host_only.starts_with("192.168.")
    }

    /// Lowercase hex encoding of `link`, matching Ruby `link.unpack('H*').first`.
    #[must_use]
    pub fn encoded_link(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(self.link.len() * 2);
        for byte in self.link.as_bytes() {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// Decodes a hex-encoded link (`Image.decoded_link`).
    #[must_use]
    pub fn decoded_link(encoded: &str) -> Option<String> {
        if !encoded.len().is_multiple_of(2) {
            return None;
        }
        let mut bytes = Vec::with_capacity(encoded.len() / 2);
        for chunk in encoded.as_bytes().chunks_exact(2) {
            let s = std::str::from_utf8(chunk).ok()?;
            let byte = u8::from_str_radix(s, 16).ok()?;
            bytes.push(byte);
        }
        String::from_utf8(bytes).ok()
    }

    /// Computes the proxied `src` URL (`Image#src`).
    #[must_use]
    pub fn src(&self, kind: &str, img_public_url: &str, my_domain: &str, img_domain: &str) -> String {
        if self.is_internal(my_domain, img_domain) {
            return self.link.clone();
        }
        if self.is_blacklisted() {
            return Self::E403_PATH.to_owned();
        }
        let filename = self.link.rsplit('/').next().unwrap_or_default();
        format!(
            "{}/{kind}/{}/{filename}",
            img_public_url.trim_end_matches('/'),
            self.encoded_link()
        )
    }
}

fn extract_host(url: &str) -> Option<&str> {
    let rest = if let Some(after) = url.strip_prefix("//") {
        after
    } else if let Some((_, after)) = url.split_once("://") {
        after
    } else {
        return None;
    };
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() { None } else { Some(host) }
}

/// Language Redis keys (`app/models/lang.rb`).
pub struct LangKeys;

impl LangKeys {
    pub const LIST_KEY: &'static str = "lang";
    pub const UNKNOWN_CODE: &'static str = "xx";

    /// Key for a single language display name (`lang/{code}`).
    #[must_use]
    pub fn item_key(code: &str) -> String {
        format!("lang/{code}")
    }
}

/// Site logo Redis keys (`app/models/logo.rb`).
pub struct LogoKeys;

impl LogoKeys {
    pub const REDIS_KEY: &'static str = "logo";
    pub const PUBLIC_PATH: &'static str = "images/logos";
}
