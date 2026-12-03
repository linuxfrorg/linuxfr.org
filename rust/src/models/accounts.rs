use laravel::model::{BelongsTo, HasMany, HasOne, model};
use laravel::time::{Timestamp, civil::Date};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

use super::community::{Bookmark, Diary, Tracker, WikiVersion};
use super::contents::{Comment, ContentKind, Node, Tagging};
use super::oauth::{OauthAccessGrant, OauthAccessToken, OauthApplication};
use super::redaction::{News, NewsVersion};

/// Account privilege roles from `app/models/account.rb`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum AccountRole {
    #[default]
    Visitor,
    Inactive,
    Maintainer,
    Moderator,
    Editor,
    Admin,
}

impl AccountRole {
    /// Returns the database string representation of this role.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Visitor => "visitor",
            Self::Inactive => "inactive",
            Self::Maintainer => "maintainer",
            Self::Moderator => "moderator",
            Self::Editor => "editor",
            Self::Admin => "admin",
        }
    }

    /// Returns whether this role represents an active (non-closed) account.
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Inactive)
    }

    /// Returns whether this role is an AMR (admin or moderator).
    #[must_use]
    pub const fn is_amr(self) -> bool {
        matches!(self, Self::Admin | Self::Moderator)
    }

    /// Returns whether this role can administer tracker entries.
    #[must_use]
    pub const fn is_tracker_admin(self) -> bool {
        matches!(self, Self::Admin | Self::Maintainer)
    }

    /// Localized French label mirroring `Account#display_role`.
    #[must_use]
    pub const fn display_fr(self, has_contents: bool) -> &'static str {
        match self {
            Self::Visitor => {
                if has_contents {
                    "contributeur"
                } else {
                    "visiteur"
                }
            }
            Self::Maintainer => "mainteneur",
            Self::Editor => "animateur",
            Self::Moderator => "modérateur",
            Self::Admin => "admin",
            Self::Inactive => "compte fermé",
        }
    }
}

/// Bitfield flags stored in `accounts.preferences` (`app/models/account.rb`).
pub struct AccountPreferences;

impl AccountPreferences {
    pub const HIDE_AVATAR: i32 = 1;
    pub const NEWS_ON_HOME: i32 = 2;
    pub const DIARIES_ON_HOME: i32 = 4;
    pub const POSTS_ON_HOME: i32 = 8;
    pub const POLLS_ON_HOME: i32 = 16;
    pub const WIKI_PAGES_ON_HOME: i32 = 32;
    pub const TRACKERS_ON_HOME: i32 = 64;
    pub const SORT_BY_DATE_ON_HOME: i32 = 128;
    pub const HIDE_SIGNATURE: i32 = 256;
    pub const SHOW_NEGATIVE_NODES: i32 = 512;
    pub const BOOKMARKS_ON_HOME: i32 = 1024;
    pub const BOARD_IN_SIDEBAR: i32 = 2048;
    pub const SHOW_EMAIL: i32 = 4096;

    /// Mapping between home-page content types and their preference bit.
    pub const HOME_TYPE_BITS: &[(ContentKind, i32)] = &[
        (ContentKind::News, Self::NEWS_ON_HOME),
        (ContentKind::Diary, Self::DIARIES_ON_HOME),
        (ContentKind::Post, Self::POSTS_ON_HOME),
        (ContentKind::Poll, Self::POLLS_ON_HOME),
        (ContentKind::WikiPage, Self::WIKI_PAGES_ON_HOME),
        (ContentKind::Tracker, Self::TRACKERS_ON_HOME),
        (ContentKind::Bookmark, Self::BOOKMARKS_ON_HOME),
    ];

    /// Bitmask covering the 6 historical content types checked by `Statistics::Users#accounts_with_no_contents`.
    pub const LEGACY_HOME_MASK: i32 = Self::NEWS_ON_HOME
        | Self::DIARIES_ON_HOME
        | Self::POSTS_ON_HOME
        | Self::POLLS_ON_HOME
        | Self::WIKI_PAGES_ON_HOME
        | Self::TRACKERS_ON_HOME;
}

static LOGIN_REGEXP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{Word}.+\-]+$").expect("valid login regex"));
static EMAIL_REGEXP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[\p{Word}.%+\-]+@[\p{Word}.\-]+\.[\w]{2,}$").expect("valid email regex"));

/// Private account information, authentication, karma, roles, and preferences (`accounts` table).
#[model(table = "accounts")]
pub struct Account {
    pub id: i32,
    pub user_id: Option<i32>,
    pub login: String,
    #[default]
    pub role: AccountRole,
    #[default]
    pub karma: i32,
    #[default]
    pub nb_votes: i32,
    pub stylesheet: Option<String>,
    pub email: String,
    #[serde(skip)]
    #[default]
    pub encrypted_password: String,
    #[serde(skip)]
    pub confirmation_token: Option<String>,
    pub confirmed_at: Option<Timestamp>,
    pub confirmation_sent_at: Option<Timestamp>,
    #[serde(skip)]
    pub reset_password_token: Option<String>,
    pub remember_created_at: Option<Timestamp>,
    #[default]
    pub sign_in_count: Option<i32>,
    pub current_sign_in_at: Option<Timestamp>,
    pub last_sign_in_at: Option<Timestamp>,
    pub current_sign_in_ip: Option<String>,
    pub last_sign_in_ip: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    #[default]
    pub preferences: i32,
    pub reset_password_sent_at: Option<Timestamp>,
    #[default]
    pub min_karma: Option<i32>,
    #[default]
    pub max_karma: Option<i32>,
    pub uploaded_stylesheet: Option<String>,
    pub last_seen_on: Option<Date>,

    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
    #[has_many]
    pub logs: HasMany<Log>,
    #[has_many(foreign_key = "owner_id")]
    pub applications: HasMany<OauthApplication>,
    #[has_many(foreign_key = "resource_owner_id")]
    pub oauth_access_grants: HasMany<OauthAccessGrant>,
    #[has_many(foreign_key = "resource_owner_id")]
    pub oauth_access_tokens: HasMany<OauthAccessToken>,
}

impl Account {
    pub const DEFAULT_KARMA: i32 = 20;
    pub const ANONYMOUS_LOGIN: &'static str = "Anonyme";
    pub const MAX_LOGIN_LEN: usize = 40;
    pub const MAX_EMAIL_LEN: usize = 128;
    pub const MAX_STYLESHEET_LEN: usize = 255;

    /// Finds the special "Anonyme" account.
    pub async fn anonymous() -> laravel::Result<Option<Self>> {
        Self::query().filter(Self::login.eq(Self::ANONYMOUS_LOGIN)).first().await
    }

    /// Returns whether `login` satisfies the Ruby validation rules.
    #[must_use]
    pub fn is_valid_login(login: &str) -> bool {
        !login.is_empty() && login.chars().count() <= Self::MAX_LOGIN_LEN && LOGIN_REGEXP.is_match(login)
    }

    /// Returns whether `email` satisfies the Ruby validation rules.
    #[must_use]
    pub fn is_valid_email(email: &str) -> bool {
        !email.is_empty() && email.chars().count() <= Self::MAX_EMAIL_LEN && EMAIL_REGEXP.is_match(email)
    }

    /// Returns whether this account can authenticate (`role != 'inactive'`).
    #[must_use]
    pub const fn is_active_for_authentication(&self) -> bool {
        self.role.is_active()
    }

    /// Returns whether the account is an admin or moderator.
    #[must_use]
    pub const fn is_amr(&self) -> bool {
        self.role.is_amr()
    }

    /// Returns whether the account can manage tracker entries.
    #[must_use]
    pub const fn is_tracker_admin(&self) -> bool {
        self.role.is_tracker_admin()
    }

    /// Returns whether the account is an admin.
    #[must_use]
    pub const fn is_admin(&self) -> bool {
        matches!(self.role, AccountRole::Admin)
    }

    /// Returns whether the account is a moderator.
    #[must_use]
    pub const fn is_moderator(&self) -> bool {
        matches!(self.role, AccountRole::Moderator)
    }

    /// Returns whether the account is an editor.
    #[must_use]
    pub const fn is_editor(&self) -> bool {
        matches!(self.role, AccountRole::Editor)
    }

    /// Returns whether the account is a maintainer.
    #[must_use]
    pub const fn is_maintainer(&self) -> bool {
        matches!(self.role, AccountRole::Maintainer)
    }

    /// Returns whether the account can post on the board given its Redis plonk status.
    #[must_use]
    pub const fn can_post_on_board(&self, plonked: bool) -> bool {
        self.is_active_for_authentication() && !plonked && self.karma > 0
    }

    /// Returns whether `viewer` can inspect this private account record.
    #[must_use]
    pub const fn viewable_by(&self, viewer: Option<&Self>) -> bool {
        match viewer {
            Some(acc) => acc.is_amr() || acc.id == self.id,
            None => false,
        }
    }

    /// Returns the non-negative remaining vote budget (`[nb_votes, 0].max`).
    #[must_use]
    pub fn effective_nb_votes(&self) -> i32 {
        self.nb_votes.max(0)
    }

    /// Computes daily vote allocation from karma: `min(3 + karma / 10, 100)`.
    #[must_use]
    pub fn compute_daily_nb_votes(karma: i32) -> i32 {
        (3 + karma.div_euclid(10)).min(100)
    }

    /// Updates `min_karma` and `max_karma` bounds to include current `karma`.
    pub fn update_karma_bounds(&mut self) {
        let max_k = self.max_karma.unwrap_or(Self::DEFAULT_KARMA);
        let min_k = self.min_karma.unwrap_or(Self::DEFAULT_KARMA);
        if self.karma > max_k {
            self.max_karma = Some(self.karma);
        } else if self.karma < min_k {
            self.min_karma = Some(self.karma);
        }
    }

    /// Applies `points` of karma and updates bounds in memory.
    pub fn apply_karma(&mut self, points: i32) {
        self.karma += points;
        self.update_karma_bounds();
    }

    /// Returns whether a bitfield preference flag is enabled.
    #[must_use]
    pub const fn has_preference(&self, bit: i32) -> bool {
        (self.preferences & bit) != 0
    }

    /// Sets or clears a bitfield preference flag in memory.
    pub const fn set_preference(&mut self, bit: i32, enabled: bool) {
        if enabled {
            self.preferences |= bit;
        } else {
            self.preferences &= !bit;
        }
    }

    /// Returns the list of content types selected for the user's home page.
    #[must_use]
    pub fn types_on_home(&self) -> Vec<ContentKind> {
        AccountPreferences::HOME_TYPE_BITS
            .iter()
            .filter_map(|&(kind, bit)| self.has_preference(bit).then_some(kind))
            .collect()
    }

    /// Returns the effective stylesheet name/URL (`Account#stylesheet_url`).
    #[must_use]
    pub fn stylesheet_url(&self) -> &str {
        if let Some(uploaded) = self.uploaded_stylesheet.as_deref()
            && !uploaded.is_empty()
        {
            return uploaded;
        }
        if let Some(sheet) = self.stylesheet.as_deref()
            && !sheet.is_empty()
        {
            return sheet;
        }
        "application"
    }

    /// Localized French description of `last_seen_on` relative to `today`.
    #[must_use]
    pub fn display_last_seen_on(&self, today: Date) -> &'static str {
        let Some(seen) = self.last_seen_on else {
            return "jamais";
        };
        let days = seen.until(today).map(|span| span.get_days()).unwrap_or(i32::MAX);
        if days <= 30 {
            "dans les 30 derniers jours"
        } else if days <= 365 {
            "il y a moins d’un an"
        } else if days <= 3 * 365 {
            "il y a moins de trois ans"
        } else {
            "il y a plus de trois ans"
        }
    }
}

/// Public profile information for content authors and commenters (`users` table).
#[model(table = "users", morph = "User", route_key = "cached_slug")]
pub struct User {
    pub id: i32,
    pub name: Option<String>,
    pub homesite: Option<String>,
    pub jabber_id: Option<String>,
    pub cached_slug: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub avatar: Option<String>,
    pub signature: Option<String>,
    pub custom_avatar_url: Option<String>,
    pub mastodon_url: Option<String>,

    #[has_one]
    pub account: HasOne<Option<Account>>,
    #[has_many]
    pub nodes: HasMany<Node>,
    #[has_many(foreign_key = "owner_id")]
    pub diaries: HasMany<Diary>,
    #[has_many(foreign_key = "owner_id")]
    pub bookmarks: HasMany<Bookmark>,
    #[has_many]
    pub news_versions: HasMany<NewsVersion>,
    #[has_many]
    pub wiki_versions: HasMany<WikiVersion>,
    #[has_many]
    pub comments: HasMany<Comment>,
    #[has_many]
    pub taggings: HasMany<Tagging>,
    #[has_many(foreign_key = "moderator_id")]
    pub moderated_news: HasMany<News>,
    #[has_many(foreign_key = "assigned_to_user_id")]
    pub assigned_trackers: HasMany<Tracker>,
    #[has_many]
    pub logs: HasMany<Log>,
}

impl User {
    pub const ANONYMOUS_USER_ID: i32 = 1;
    pub const COLLECTIVE_NAME: &'static str = "Collectif";
    pub const COLLECTIVE_EMAIL: &'static str = "collectif@linuxfr.org";
    pub const DEFAULT_AVATAR_PATH: &'static str = "/images/default-avatar.svg";

    /// Finds the collective user (`name = 'Collectif'`).
    pub async fn collective() -> laravel::Result<Option<Self>> {
        Self::query().filter(Self::name.eq(Some(Self::COLLECTIVE_NAME.to_owned()))).first().await
    }

    /// Returns the display name or falls back to `cached_slug`.
    #[must_use]
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.cached_slug)
    }

    /// Returns the avatar URL (uploaded path, custom proxied URL, or default avatar path).
    #[must_use]
    pub fn avatar_url(&self, public_url: &str) -> String {
        if let Some(avatar) = self.avatar.as_deref()
            && !avatar.is_empty()
        {
            return avatar.to_owned();
        }
        if let Some(custom) = self.custom_avatar_url.as_deref()
            && !custom.is_empty()
        {
            return custom.to_owned();
        }
        format!("{}{}", public_url.trim_end_matches('/'), Self::DEFAULT_AVATAR_PATH)
    }
}

/// Audit log entry for moderation/account events (`logs` table).
#[model(table = "logs")]
pub struct Log {
    pub id: i32,
    pub account_id: i32,
    pub description: Option<String>,
    pub created_at: Option<Timestamp>,
    pub user_id: Option<i32>,

    #[belongs_to]
    pub account: BelongsTo<Account>,
    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
}
