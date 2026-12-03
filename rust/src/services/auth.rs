//! Devise-compatible authentication, session/remember tokens, and Canable authorization.
//!
//! Mirrors `app/models/account.rb`, `config/initializers/devise.rb`,
//! `config/initializers/canable.rb`, and model `*_by?` ACL methods.

use std::fmt;

use bcrypt::Version;
use chrono::{DateTime, Duration, Utc};
use laravel::auth::Authenticatable;
use laravel::hash::PasswordHash;
use laravel::session::Session;
use serde::{Deserialize, Serialize};

/// Default Devise bcrypt cost (`config.stretches = 10` in `config/initializers/devise.rb`).
pub const DEVISE_DEFAULT_COST: u32 = 10;
/// Default Devise remember period (`2 weeks`).
pub const REMEMBER_FOR_SECONDS: i64 = 14 * 24 * 60 * 60;
/// Devise reset-password validity window (`config.reset_password_within = 24.hours`).
pub const RESET_PASSWORD_WITHIN_SECONDS: i64 = 24 * 60 * 60;
/// Default karma for new accounts (`Account.default_karma`).
pub const DEFAULT_KARMA: i32 = 20;
/// Default comment edition period in minutes (`Comment::EDITION_PERIOD_IN_MINUTES`).
pub const COMMENT_EDITION_PERIOD_MINUTES: i64 = 30;
/// Session key storing the signed-in account ID.
pub const SESSION_ACCOUNT_ID_KEY: &str = "account_id";

/// Account roles matching `accounts.role` state machine in `app/models/account.rb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccountRole {
    #[default]
    Visitor,
    Maintainer,
    Editor,
    Moderator,
    Admin,
    Inactive,
}

impl AccountRole {
    /// Parses a role string from `accounts.role`.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "admin" => Self::Admin,
            "moderator" => Self::Moderator,
            "editor" => Self::Editor,
            "maintainer" => Self::Maintainer,
            "inactive" => Self::Inactive,
            _ => Self::Visitor,
        }
    }

    /// Returns the database string representation (`"visitor"`, `"admin"`, etc.).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Visitor => "visitor",
            Self::Maintainer => "maintainer",
            Self::Editor => "editor",
            Self::Moderator => "moderator",
            Self::Admin => "admin",
            Self::Inactive => "inactive",
        }
    }

    /// Returns the French label matching `Account#display_role(has_contents)`.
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

impl fmt::Display for AccountRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Preference bitfield flags matching `bitfield :preferences` in `app/models/account.rb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum PreferenceFlag {
    HideAvatar = 1,
    NewsOnHome = 2,
    DiariesOnHome = 4,
    PostsOnHome = 8,
    PollsOnHome = 16,
    WikiPagesOnHome = 32,
    TrackersOnHome = 64,
    SortByDateOnHome = 128,
    HideSignature = 256,
    ShowNegativeNodes = 512,
    BookmarksOnHome = 1024,
    BoardInSidebar = 2048,
    ShowEmail = 4096,
}

/// Authenticated account snapshot used for Devise auth, `laravel::auth`, and Canable ACL checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountAuth {
    pub id: i32,
    pub user_id: Option<i32>,
    pub login: String,
    pub email: String,
    pub role: AccountRole,
    pub karma: i32,
    pub nb_votes: i32,
    pub preferences: i32,
    #[serde(skip_serializing)]
    pub encrypted_password: String,
    pub confirmed_at: Option<DateTime<Utc>>,
    pub remember_created_at: Option<DateTime<Utc>>,
    pub reset_password_sent_at: Option<DateTime<Utc>>,
    /// Whether the account is currently comment-blocked in Redis (`block/{id}`).
    pub is_blocked: bool,
    /// Whether the account is currently board-plonked in Redis (`plonk/{id}`).
    pub is_plonked: bool,
}

impl AccountAuth {
    /// Returns whether `role == Admin`.
    #[must_use]
    pub const fn is_admin(&self) -> bool {
        matches!(self.role, AccountRole::Admin)
    }

    /// Returns whether `role == Moderator`.
    #[must_use]
    pub const fn is_moderator(&self) -> bool {
        matches!(self.role, AccountRole::Moderator)
    }

    /// Returns whether `role == Editor`.
    #[must_use]
    pub const fn is_editor(&self) -> bool {
        matches!(self.role, AccountRole::Editor)
    }

    /// Returns whether `role == Maintainer`.
    #[must_use]
    pub const fn is_maintainer(&self) -> bool {
        matches!(self.role, AccountRole::Maintainer)
    }

    /// Admin or Moderator (`Account#amr?`).
    #[must_use]
    pub const fn is_amr(&self) -> bool {
        self.is_admin() || self.is_moderator()
    }

    /// Admin or Maintainer (`Account#tracker_admin?`).
    #[must_use]
    pub const fn is_tracker_admin(&self) -> bool {
        self.is_admin() || self.is_maintainer()
    }

    /// Whether the account is active (not `inactive`) and email-confirmed (`Account#active_for_authentication?`).
    #[must_use]
    pub const fn active_for_authentication(&self) -> bool {
        !matches!(self.role, AccountRole::Inactive) && self.confirmed_at.is_some()
    }

    /// Matches `Account#can_post_on_board?`.
    #[must_use]
    pub const fn can_post_on_board(&self) -> bool {
        self.active_for_authentication() && !self.is_plonked && self.karma > 0
    }

    /// Matches `Account#can_block?` / `Account#can_plonk?`.
    #[must_use]
    pub const fn can_moderate_users(&self) -> bool {
        self.is_amr()
    }

    /// Non-negative vote count (`Account#nb_votes`).
    #[must_use]
    pub fn available_votes(&self) -> i32 {
        self.nb_votes.max(0)
    }

    /// Checks a preference bitfield flag.
    #[must_use]
    pub const fn has_preference(&self, flag: PreferenceFlag) -> bool {
        (self.preferences & (flag as i32)) != 0
    }

    /// Returns the content types enabled on home matching `Account#types_on_home`.
    #[must_use]
    pub fn types_on_home(&self) -> Vec<&'static str> {
        let mut types = Vec::new();
        if self.has_preference(PreferenceFlag::NewsOnHome) {
            types.push("News");
        }
        if self.has_preference(PreferenceFlag::DiariesOnHome) {
            types.push("Diary");
        }
        if self.has_preference(PreferenceFlag::PostsOnHome) {
            types.push("Post");
        }
        if self.has_preference(PreferenceFlag::PollsOnHome) {
            types.push("Poll");
        }
        if self.has_preference(PreferenceFlag::WikiPagesOnHome) {
            types.push("WikiPage");
        }
        if self.has_preference(PreferenceFlag::TrackersOnHome) {
            types.push("Tracker");
        }
        if self.has_preference(PreferenceFlag::BookmarksOnHome) {
            types.push("Bookmark");
        }
        types
    }

    /// Extracts Devise's authenticatable salt (`encrypted_password[..29]`).
    #[must_use]
    pub fn authenticatable_salt(&self) -> Option<&str> {
        authenticatable_salt(&self.encrypted_password)
    }
}

impl Authenticatable for AccountAuth {
    type Id = i32;
    const LOGIN_FIELD: &'static str = "login";

    fn auth_id(&self) -> Self::Id {
        self.id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        // PasswordHash is a newtype over String; callers storing AccountAuth with
        // Option<PasswordHash> can convert directly. Returning None here avoids allocation
        // when verifying via Devise `verify_password` with optional pepper.
        None
    }

    fn remember_token(&self) -> Option<&str> {
        self.authenticatable_salt()
    }
}

// ---------------------------------------------------------------------------
// Devise bcrypt password verification & hashing
// ---------------------------------------------------------------------------

/// Verifies a plaintext password against a Devise `encrypted_password` bcrypt hash.
///
/// Supports Devise's optional `pepper` (`config/initializers/secrets.rb`), which Devise
/// concatenates to the password prior to bcrypt hashing (`password + pepper`).
#[must_use]
pub fn verify_password(password: &str, encrypted_password: &str, pepper: Option<&str>) -> bool {
    if encrypted_password.is_empty() {
        return false;
    }
    let candidate = apply_pepper(password, pepper);
    bcrypt::verify(candidate.as_bytes(), encrypted_password).unwrap_or(false)
}

/// Async version of [`verify_password`] running on Tokio's blocking pool.
pub async fn verify_password_async(
    password: &str,
    encrypted_password: &str,
    pepper: Option<&str>,
) -> bool {
    if encrypted_password.is_empty() {
        return false;
    }
    let candidate = apply_pepper(password, pepper);
    let hash = encrypted_password.to_owned();
    tokio::task::spawn_blocking(move || bcrypt::verify(candidate.as_bytes(), &hash).unwrap_or(false))
        .await
        .unwrap_or(false)
}

/// Hashes a password in Devise-compatible `$2a$` bcrypt format.
///
/// # Errors
///
/// Fails if bcrypt rejects the requested `cost` (must be in `4..=31`).
pub fn hash_password(password: &str, cost: u32, pepper: Option<&str>) -> anyhow::Result<String> {
    let candidate = apply_pepper(password, pepper);
    let parts = bcrypt::hash_with_result(candidate.as_bytes(), cost)?;
    Ok(parts.format_for_version(Version::TwoA))
}

/// Async version of [`hash_password`] running on Tokio's blocking pool.
pub async fn hash_password_async(
    password: &str,
    cost: u32,
    pepper: Option<&str>,
) -> anyhow::Result<String> {
    let candidate = apply_pepper(password, pepper);
    let parts = tokio::task::spawn_blocking(move || bcrypt::hash_with_result(candidate.as_bytes(), cost))
        .await
        .map_err(|e| anyhow::anyhow!("bcrypt join error: {e}"))??;
    Ok(parts.format_for_version(Version::TwoA))
}

fn apply_pepper(password: &str, pepper: Option<&str>) -> String {
    match pepper {
        Some(p) if !p.is_empty() => format!("{password}{p}"),
        _ => password.to_owned(),
    }
}

/// Returns Devise's `authenticatable_salt` (the 29-byte version+cost+salt prefix of a bcrypt hash).
#[must_use]
pub fn authenticatable_salt(encrypted_password: &str) -> Option<&str> {
    if encrypted_password.len() >= 29 && encrypted_password.starts_with("$2") {
        encrypted_password.get(..29)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Session & Remember / Reset / Confirmation token helpers
// ---------------------------------------------------------------------------

/// Generates a URL-safe alphanumeric token (e.g. for confirmation or reset tokens).
#[must_use]
pub fn generate_token(length: usize) -> String {
    laravel::str::random(length)
}

/// Stores the signed-in account ID in a `laravel::session::Session`.
pub fn store_account_in_session(session: &Session, account_id: i32) {
    session.put(SESSION_ACCOUNT_ID_KEY, account_id);
}

/// Reads the signed-in account ID from a `laravel::session::Session`.
#[must_use]
pub fn session_account_id(session: &Session) -> Option<i32> {
    session.get::<i32>(SESSION_ACCOUNT_ID_KEY)
}

/// Removes the signed-in account ID from a `laravel::session::Session`.
pub fn clear_account_from_session(session: &Session) {
    session.forget(SESSION_ACCOUNT_ID_KEY);
}

/// Creates an HMAC-SHA256 signed remember-me token containing `(account_id, salt, issued_at)`.
#[must_use]
pub fn sign_remember_token(
    account_id: i32,
    authenticatable_salt: &str,
    issued_at: DateTime<Utc>,
    secret: &[u8],
) -> String {
    let payload = format!("{account_id}:{}:{authenticatable_salt}", issued_at.timestamp());
    let sig = hmac_sha256_hex(secret, payload.as_bytes());
    format!("{payload}:{sig}")
}

/// Verifies an HMAC-SHA256 signed remember-me token and checks its age against `REMEMBER_FOR_SECONDS`.
///
/// Returns `Some((account_id, authenticatable_salt))` when valid and unexpired.
#[must_use]
pub fn verify_remember_token(
    token: &str,
    expected_salt: &str,
    now: DateTime<Utc>,
    secret: &[u8],
) -> Option<(i32, String)> {
    let (payload, sig) = token.rsplit_once(':')?;
    let expected_sig = hmac_sha256_hex(secret, payload.as_bytes());
    if !constant_time_eq_hex(&expected_sig, sig) {
        return None;
    }

    let mut parts = payload.splitn(3, ':');
    let account_id: i32 = parts.next()?.parse().ok()?;
    let issued_ts: i64 = parts.next()?.parse().ok()?;
    let salt = parts.next()?;

    if salt != expected_salt {
        return None;
    }

    let issued_at = DateTime::<Utc>::from_timestamp(issued_ts, 0)?;
    if now.signed_duration_since(issued_at) > Duration::seconds(REMEMBER_FOR_SECONDS) {
        return None;
    }

    Some((account_id, salt.to_owned()))
}

fn constant_time_eq_hex(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = sha256(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut o_key_pad = [0u8; BLOCK_SIZE];
    let mut i_key_pad = [0u8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        o_key_pad[i] = key_block[i] ^ 0x5c;
        i_key_pad[i] = key_block[i] ^ 0x36;
    }

    let mut inner = Vec::with_capacity(BLOCK_SIZE + message.len());
    inner.extend_from_slice(&i_key_pad);
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);

    let mut outer = Vec::with_capacity(BLOCK_SIZE + 32);
    outer.extend_from_slice(&o_key_pad);
    outer.extend_from_slice(&inner_hash);
    let mac = sha256(&outer);

    let mut hex = String::with_capacity(64);
    for b in mac {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Checks whether a Devise `remember_created_at` timestamp is still within `REMEMBER_FOR_SECONDS`.
#[must_use]
pub fn is_remember_period_valid(remember_created_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    let Some(created_at) = remember_created_at else {
        return false;
    };
    now.signed_duration_since(created_at) <= Duration::seconds(REMEMBER_FOR_SECONDS)
}

/// Checks whether a Devise `reset_password_sent_at` timestamp is still within `24 hours`.
#[must_use]
pub fn is_reset_password_valid(reset_password_sent_at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    let Some(sent_at) = reset_password_sent_at else {
        return false;
    };
    now.signed_duration_since(sent_at) <= Duration::seconds(RESET_PASSWORD_WITHIN_SECONDS)
}

// ---------------------------------------------------------------------------
// Role helpers (standalone functions requested by spec)
// ---------------------------------------------------------------------------

/// Returns `true` if `account` has the `admin` role.
#[must_use]
pub fn is_admin(account: Option<&AccountAuth>) -> bool {
    account.is_some_and(AccountAuth::is_admin)
}

/// Returns `true` if `account` has the `moderator` role.
#[must_use]
pub fn is_moderator(account: Option<&AccountAuth>) -> bool {
    account.is_some_and(AccountAuth::is_moderator)
}

/// Returns `true` if `account` has the `editor` role.
#[must_use]
pub fn is_editor(account: Option<&AccountAuth>) -> bool {
    account.is_some_and(AccountAuth::is_editor)
}

/// Returns `true` if `account` has the `maintainer` role.
#[must_use]
pub fn is_maintainer(account: Option<&AccountAuth>) -> bool {
    account.is_some_and(AccountAuth::is_maintainer)
}

/// Returns `true` if `account` is an admin or moderator (`Account#amr?`).
#[must_use]
pub fn is_amr(account: Option<&AccountAuth>) -> bool {
    account.is_some_and(AccountAuth::is_amr)
}

/// Returns `true` if `account` is an admin or maintainer (`Account#tracker_admin?`).
#[must_use]
pub fn is_tracker_admin(account: Option<&AccountAuth>) -> bool {
    account.is_some_and(AccountAuth::is_tracker_admin)
}

// ---------------------------------------------------------------------------
// Canable ACL (`config/initializers/canable.rb` + model `*_by?` methods)
// ---------------------------------------------------------------------------

/// Trait matching `Canable::Ables` (`viewable_by?`, `creatable_by?`, `updatable_by?`, `destroyable_by?`, etc.).
pub trait CanableResource {
    fn viewable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn creatable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn updatable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn destroyable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn votable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn commentable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn taggable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn acceptable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn refusable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn rewritable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn followupable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn erasable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn reassignable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn resetable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn pppable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }

    fn answerable_by(&self, account: Option<&AccountAuth>) -> bool {
        let _ = account;
        false
    }
}

/// Checks `can_read` (`viewable_by?`) matching Canable.
#[must_use]
pub fn can_read<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    resource.viewable_by(account)
}

/// Alias for [`can_read`].
#[must_use]
pub fn can_view<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    resource.viewable_by(account)
}

/// Checks `can_create` (`creatable_by?`) matching Canable (`current_account && ...`).
#[must_use]
pub fn can_create<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.creatable_by(account)
}

/// Checks `can_update` (`updatable_by?`) matching Canable (`current_account && ...`).
#[must_use]
pub fn can_update<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.updatable_by(account)
}

/// Checks `can_destroy` (`destroyable_by?`) matching Canable (`current_account && ...`).
#[must_use]
pub fn can_destroy<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.destroyable_by(account)
}

pub fn can_vote<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.votable_by(account)
}

pub fn can_comment<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.commentable_by(account)
}

pub fn can_tag<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.taggable_by(account)
}

pub fn can_accept<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.acceptable_by(account)
}

pub fn can_refuse<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.refusable_by(account)
}

pub fn can_rewrite<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.rewritable_by(account)
}

pub fn can_followup<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.followupable_by(account)
}

pub fn can_erase<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.erasable_by(account)
}

pub fn can_reassign<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.reassignable_by(account)
}

pub fn can_reset<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.resetable_by(account)
}

pub fn can_ppp<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    account.is_some() && resource.pppable_by(account)
}

pub fn can_answer<R: CanableResource>(account: Option<&AccountAuth>, resource: &R) -> bool {
    resource.answerable_by(account)
}

/// Board channel types matching `Board::TYPES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardType {
    Free,
    Writing,
    Amr,
    News,
}

/// News states matching `News` state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewsState {
    Draft,
    Candidate,
    Published,
    Refused,
}

/// Poll states matching `Poll` state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollState {
    Draft,
    Published,
    Archived,
    Refused,
}

/// Concrete resource descriptors implementing LinuxFr's exact Canable ACL rules.
#[derive(Debug, Clone)]
pub enum ResourceAcl {
    Account {
        target_account_id: i32,
    },
    News {
        state: NewsState,
        public: bool,
        score: i32,
        accept_threshold: i32,
        refuse_threshold: i32,
        owner_user_id: Option<i32>,
        too_old_for_comments: bool,
        already_voted: bool,
        only_edited_by_owner: bool,
    },
    Diary {
        public: bool,
        owner_user_id: Option<i32>,
        too_old_for_comments: bool,
        already_voted: bool,
    },
    Post {
        public: bool,
        owner_user_id: Option<i32>,
        too_old_for_comments: bool,
        already_voted: bool,
    },
    Tracker {
        public: bool,
        owner_user_id: Option<i32>,
        already_voted: bool,
    },
    Bookmark {
        public: bool,
        owner_user_id: Option<i32>,
        too_old_for_comments: bool,
        already_voted: bool,
    },
    WikiPage {
        public: bool,
        owner_user_id: Option<i32>,
        already_voted: bool,
    },
    Poll {
        state: PollState,
        has_voted_ip: bool,
    },
    Comment {
        deleted: bool,
        user_id: Option<i32>,
        within_edition_period: bool,
        has_children: bool,
        older_than_3_months: bool,
        already_voted: bool,
        parent_commentable: bool,
    },
    Board {
        board_type: BoardType,
        news_updatable: bool,
    },
    Tag,
}

fn content_votable(
    account: Option<&AccountAuth>,
    visible: bool,
    owner_user_id: Option<i32>,
    already_voted: bool,
) -> bool {
    let Some(acc) = account else { return false };
    visible
        && owner_user_id != acc.user_id
        && (acc.available_votes() > 0 || acc.is_amr())
        && !already_voted
}

impl CanableResource for ResourceAcl {
    fn viewable_by(&self, account: Option<&AccountAuth>) -> bool {
        match self {
            Self::Account { target_account_id } => {
                account.is_some_and(|a| a.is_amr() || a.id == *target_account_id)
            }
            Self::News { state, .. } => {
                *state == NewsState::Published
                    || (account.is_some() && *state == NewsState::Draft)
                    || is_amr(account)
            }
            Self::Diary { public, .. }
            | Self::Post { public, .. }
            | Self::Tracker { public, .. }
            | Self::Bookmark { public, .. }
            | Self::WikiPage { public, .. } => *public || is_admin(account),
            Self::Poll { state, .. } => {
                matches!(state, PollState::Published | PollState::Archived) || is_amr(account)
            }
            Self::Comment { deleted, .. } => !deleted || is_admin(account),
            Self::Board {
                board_type,
                news_updatable,
            } => {
                let Some(acc) = account else { return false };
                match board_type {
                    BoardType::News => *news_updatable,
                    BoardType::Amr => acc.is_amr(),
                    BoardType::Writing => acc.can_post_on_board(),
                    BoardType::Free => true,
                }
            }
            Self::Tag => true,
        }
    }

    fn creatable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::Diary { .. } | Self::Bookmark { .. } => acc.karma > 0,
            Self::WikiPage { .. } => acc.karma > DEFAULT_KARMA,
            Self::Post { .. } | Self::Tracker { .. } | Self::News { .. } => true,
            Self::Comment {
                parent_commentable, ..
            } => *parent_commentable && !acc.is_blocked,
            Self::Board { .. } => acc.can_post_on_board() && self.viewable_by(Some(acc)),
            _ => false,
        }
    }

    fn updatable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News { state, .. } => {
                if *state == NewsState::Published {
                    acc.is_amr()
                } else {
                    self.viewable_by(Some(acc))
                }
            }
            Self::Diary { .. } | Self::Bookmark { .. } | Self::Tag => acc.is_amr(),
            Self::Post { owner_user_id, .. } => {
                acc.is_amr() || (*owner_user_id == acc.user_id && acc.user_id.is_some())
            }
            Self::Tracker { owner_user_id, .. } => {
                acc.is_tracker_admin()
                    || acc.is_moderator()
                    || (*owner_user_id == acc.user_id && acc.user_id.is_some())
            }
            Self::WikiPage { .. } => acc.karma > DEFAULT_KARMA,
            Self::Poll { .. } => acc.is_amr(),
            Self::Comment {
                user_id,
                within_edition_period,
                has_children,
                ..
            } => {
                acc.is_amr()
                    || (*user_id == acc.user_id
                        && acc.user_id.is_some()
                        && *within_edition_period
                        && !*has_children)
            }
            _ => false,
        }
    }

    fn destroyable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News { .. }
            | Self::Diary { .. }
            | Self::Post { .. }
            | Self::Bookmark { .. }
            | Self::WikiPage { .. }
            | Self::Comment { .. } => acc.is_amr(),
            Self::Tracker { .. } => acc.is_maintainer() || acc.is_amr(),
            Self::Poll { .. } => acc.is_admin(),
            _ => false,
        }
    }

    fn votable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News {
                state,
                public,
                owner_user_id,
                already_voted,
                ..
            } => {
                content_votable(Some(acc), *public, *owner_user_id, *already_voted)
                    || (acc.is_amr()
                        && *state == NewsState::Candidate
                        && *owner_user_id != acc.user_id)
            }
            Self::Diary {
                public,
                owner_user_id,
                already_voted,
                ..
            }
            | Self::Post {
                public,
                owner_user_id,
                already_voted,
                ..
            }
            | Self::Tracker {
                public,
                owner_user_id,
                already_voted,
                ..
            }
            | Self::Bookmark {
                public,
                owner_user_id,
                already_voted,
                ..
            }
            | Self::WikiPage {
                public,
                owner_user_id,
                already_voted,
                ..
            } => content_votable(Some(acc), *public, *owner_user_id, *already_voted),
            Self::Comment {
                deleted,
                user_id,
                older_than_3_months,
                already_voted,
                ..
            } => {
                !*deleted
                    && *user_id != acc.user_id
                    && !*older_than_3_months
                    && (acc.available_votes() > 0 || acc.is_amr())
                    && !*already_voted
            }
            _ => false,
        }
    }

    fn commentable_by(&self, account: Option<&AccountAuth>) -> bool {
        match self {
            Self::News {
                state,
                too_old_for_comments,
                ..
            } => self.viewable_by(account) && !*too_old_for_comments && *state == NewsState::Published,
            Self::Diary {
                too_old_for_comments,
                ..
            }
            | Self::Post {
                too_old_for_comments,
                ..
            }
            | Self::Bookmark {
                too_old_for_comments,
                ..
            } => self.viewable_by(account) && !*too_old_for_comments,
            Self::Tracker { .. } | Self::WikiPage { .. } => self.viewable_by(account),
            _ => false,
        }
    }

    fn taggable_by(&self, account: Option<&AccountAuth>) -> bool {
        match self {
            Self::News {
                state,
                public,
                owner_user_id,
                ..
            } => {
                (*public && self.viewable_by(account))
                    || is_amr(account)
                    || is_editor(account)
                    || (*state == NewsState::Draft
                        && account.is_some_and(|a| *owner_user_id == a.user_id))
            }
            Self::Diary { public, .. }
            | Self::Post { public, .. }
            | Self::Tracker { public, .. }
            | Self::Bookmark { public, .. }
            | Self::WikiPage { public, .. } => *public && self.viewable_by(account),
            _ => false,
        }
    }

    fn acceptable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News {
                score,
                accept_threshold,
                ..
            } => acc.is_admin() || (acc.is_moderator() && *score > *accept_threshold),
            Self::Poll { .. } => acc.is_amr(),
            _ => false,
        }
    }

    fn refusable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News {
                score,
                refuse_threshold,
                ..
            } => acc.is_admin() || (acc.is_moderator() && *score < *refuse_threshold),
            Self::Poll { .. } => acc.is_amr(),
            _ => false,
        }
    }

    fn rewritable_by(&self, account: Option<&AccountAuth>) -> bool {
        self.refusable_by(account)
    }

    fn followupable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News { state, .. } => *state == NewsState::Draft && (acc.is_editor() || acc.is_admin()),
            _ => false,
        }
    }

    fn erasable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News {
                only_edited_by_owner,
                ..
            } => acc.is_editor() || acc.is_amr() || *only_edited_by_owner,
            _ => false,
        }
    }

    fn reassignable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News { .. } => acc.is_editor() || acc.is_amr(),
            _ => false,
        }
    }

    fn resetable_by(&self, account: Option<&AccountAuth>) -> bool {
        is_admin(account) && matches!(self, Self::News { .. })
    }

    fn pppable_by(&self, account: Option<&AccountAuth>) -> bool {
        let Some(acc) = account else { return false };
        match self {
            Self::News { state, .. } => acc.is_amr() && *state == NewsState::Published,
            _ => false,
        }
    }

    fn answerable_by(&self, _account: Option<&AccountAuth>) -> bool {
        match self {
            Self::Poll {
                state,
                has_voted_ip,
            } => *state == PollState::Published && !*has_voted_ip,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_account(role: AccountRole) -> AccountAuth {
        AccountAuth {
            id: 1,
            user_id: Some(10),
            login: "alice".to_owned(),
            email: "alice@example.org".to_owned(),
            role,
            karma: 25,
            nb_votes: 5,
            preferences: 0,
            encrypted_password: String::new(),
            confirmed_at: Some(Utc::now()),
            remember_created_at: None,
            reset_password_sent_at: None,
            is_blocked: false,
            is_plonked: false,
        }
    }

    #[test]
    fn devise_bcrypt_and_pepper_work() {
        let hash = hash_password("s3cr3t", 4, Some("pepper123")).expect("hash");
        assert!(hash.starts_with("$2a$04$"));
        assert!(verify_password("s3cr3t", &hash, Some("pepper123")));
        assert!(!verify_password("s3cr3t", &hash, None));
        assert!(authenticatable_salt(&hash).is_some());
    }

    #[test]
    fn remember_token_round_trip() {
        let secret = b"super-secret-signing-key";
        let now = Utc::now();
        let token = sign_remember_token(42, "$2a$10$abcdefghijklmnopqrstuv", now, secret);
        let parsed = verify_remember_token(&token, "$2a$10$abcdefghijklmnopqrstuv", now, secret);
        assert_eq!(parsed, Some((42, "$2a$10$abcdefghijklmnopqrstuv".to_owned())));
        assert!(verify_remember_token(&token, "$2a$10$wrong", now, secret).is_none());
    }

    #[test]
    fn canable_checks_roles_and_karma() {
        let visitor = sample_account(AccountRole::Visitor);
        let mod_acc = sample_account(AccountRole::Moderator);
        let wiki = ResourceAcl::WikiPage {
            public: true,
            owner_user_id: Some(99),
            already_voted: false,
        };
        assert!(can_update(Some(&visitor), &wiki));
        assert!(!can_destroy(Some(&visitor), &wiki));
        assert!(can_destroy(Some(&mod_acc), &wiki));
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vector() {
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
