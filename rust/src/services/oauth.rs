//! Doorkeeper-compatible OAuth2 helpers using `oauth_applications`,
//! `oauth_access_tokens`, and `oauth_access_grants`.
//!
//! Mirrors `config/initializers/doorkeeper.rb` and `app/controllers/api/v1/*`:
//! - Default scope: `account`; optional scopes: `board`, `diary`, `news`
//! - Access token lifetime: 1 day (`86_400` s), refresh tokens enabled
//! - Authorization code lifetime: 10 minutes (`600` s)
//! - Bearer extraction from `Authorization: Bearer ...` header or `access_token` / `bearer_token` params

use chrono::{DateTime, Duration, Utc};
use laravel::db;
use laravel::http::Request;
use laravel::time::civil::DateTime as CivilDateTime;
use serde::{Deserialize, Serialize};

/// Default Doorkeeper access token lifetime (`access_token_expires_in 1.day`).
pub const ACCESS_TOKEN_EXPIRES_IN: i32 = 86_400;
/// Default Doorkeeper authorization code lifetime (`10.minutes`).
pub const AUTHORIZATION_CODE_EXPIRES_IN: i32 = 600;
/// Default OAuth2 scope (`default_scopes :account`).
pub const DEFAULT_SCOPE: &str = "account";
/// Allowed scopes (`account`, `board`, `diary`, `news`).
pub const VALID_SCOPES: &[&str] = &["account", "board", "diary", "news"];
/// Native redirect URI supported by Doorkeeper.
pub const NATIVE_REDIRECT_URI: &str = "urn:ietf:wg:oauth:2.0:oob";

/// Row in `oauth_applications`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthApplication {
    pub id: i32,
    pub name: String,
    pub uid: String,
    #[serde(skip_serializing)]
    pub secret: String,
    pub redirect_uri: String,
    pub owner_id: i32,
    pub owner_type: Option<String>,
    pub scopes: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Row in `oauth_access_tokens`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthAccessToken {
    pub id: i32,
    pub resource_owner_id: Option<i32>,
    pub application_id: i32,
    pub token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i32>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub scopes: Option<String>,
}

/// Row in `oauth_access_grants`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthAccessGrant {
    pub id: i32,
    pub resource_owner_id: i32,
    pub application_id: i32,
    pub token: String,
    pub expires_in: i32,
    pub redirect_uri: String,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub scopes: Option<String>,
}

/// Standard OAuth2 token endpoint JSON payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub scope: String,
    pub created_at: i64,
}

impl OAuthAccessToken {
    /// Returns `true` if `revoked_at` is set.
    #[must_use]
    pub const fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// Returns `true` if `expires_in` is set and `created_at + expires_in <= now`.
    #[must_use]
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        let Some(ttl) = self.expires_in else {
            return false;
        };
        self.created_at + Duration::seconds(i64::from(ttl)) <= now
    }

    /// Returns `true` if the token is neither revoked nor expired.
    #[must_use]
    pub fn is_accessible(&self, now: DateTime<Utc>) -> bool {
        !self.is_revoked() && !self.is_expired(now)
    }

    /// Checks whether the token grants `required_scope` (defaulting to `"account"` if scopes empty).
    #[must_use]
    pub fn has_scope(&self, required_scope: &str) -> bool {
        let scopes_str = self
            .scopes
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_SCOPE);
        parse_scopes(scopes_str).iter().any(|s| s == required_scope)
    }

    /// Converts this record to a RFC 6749 [`TokenResponse`].
    #[must_use]
    pub fn to_token_response(&self) -> TokenResponse {
        TokenResponse {
            access_token: self.token.clone(),
            token_type: "Bearer".to_owned(),
            expires_in: self.expires_in,
            refresh_token: self.refresh_token.clone(),
            scope: self
                .scopes
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_SCOPE.to_owned()),
            created_at: self.created_at.timestamp(),
        }
    }
}

impl OAuthAccessGrant {
    /// Returns `true` if `revoked_at` is set.
    #[must_use]
    pub const fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// Returns `true` if `created_at + expires_in <= now`.
    #[must_use]
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.created_at + Duration::seconds(i64::from(self.expires_in)) <= now
    }

    /// Returns `true` if the authorization code is valid for exchange.
    #[must_use]
    pub fn is_accessible(&self, now: DateTime<Utc>) -> bool {
        !self.is_revoked() && !self.is_expired(now)
    }
}

/// Errors produced by OAuth2 validation and token lookup/exchange helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthError {
    MissingToken,
    InvalidToken,
    RevokedToken,
    ExpiredToken,
    InsufficientScope { required: String },
    InvalidClient,
    InvalidGrant,
    InvalidRedirectUri,
    InvalidScope(String),
    Database(String),
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingToken => f.write_str("Missing OAuth2 bearer token"),
            Self::InvalidToken => f.write_str("Invalid OAuth2 access token"),
            Self::RevokedToken => f.write_str("OAuth2 access token has been revoked"),
            Self::ExpiredToken => f.write_str("OAuth2 access token has expired"),
            Self::InsufficientScope { required } => {
                write!(f, "OAuth2 token lacks required scope `{required}`")
            }
            Self::InvalidClient => f.write_str("Invalid OAuth2 client credentials"),
            Self::InvalidGrant => f.write_str("Invalid, expired, or revoked authorization grant"),
            Self::InvalidRedirectUri => f.write_str("Redirect URI does not match application"),
            Self::InvalidScope(scope) => write!(f, "Unsupported OAuth2 scope `{scope}`"),
            Self::Database(msg) => write!(f, "OAuth2 database error: {msg}"),
        }
    }
}

impl std::error::Error for OAuthError {}

// ---------------------------------------------------------------------------
// Token, client credential, scope, and URI helpers
// ---------------------------------------------------------------------------

/// Generates a 64-character random Doorkeeper token / authorization code.
#[must_use]
pub fn generate_doorkeeper_token() -> String {
    laravel::str::random(64)
}

/// Generates a `(uid, secret)` pair for a new `oauth_applications` record.
#[must_use]
pub fn generate_client_credentials() -> (String, String) {
    (laravel::str::random(43), laravel::str::random(64))
}

/// Splits a space-delimited OAuth2 scope string into unique scopes, preserving order.
#[must_use]
pub fn parse_scopes(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split_whitespace() {
        let s = part.trim();
        if !s.is_empty() && !out.iter().any(|existing| existing == s) {
            out.push(s.to_owned());
        }
    }
    out
}

/// Validates requested scopes against [`VALID_SCOPES`], falling back to `["account"]` if empty.
///
/// # Errors
///
/// Returns [`OAuthError::InvalidScope`] if an unrecognized scope is requested.
pub fn normalize_and_validate_scopes(raw: Option<&str>) -> Result<String, OAuthError> {
    let parsed = raw.map(parse_scopes).unwrap_or_default();
    if parsed.is_empty() {
        return Ok(DEFAULT_SCOPE.to_owned());
    }
    for scope in &parsed {
        if !VALID_SCOPES.contains(&scope.as_str()) {
            return Err(OAuthError::InvalidScope(scope.clone()));
        }
    }
    Ok(parsed.join(" "))
}

/// Checks whether a candidate `redirect_uri` matches one of the newline/space-separated URIs
/// registered on an `OAuthApplication`.
#[must_use]
pub fn redirect_uri_matches(registered_uris: &str, candidate: &str) -> bool {
    let candidate = candidate.trim();
    if candidate.is_empty() {
        return false;
    }
    registered_uris
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .any(|uri| uri == candidate)
}

/// Extracts a bearer token from an `Authorization` header value (`"Bearer <token>"`).
#[must_use]
pub fn extract_bearer_from_header(header_value: &str) -> Option<&str> {
    let (scheme, token) = header_value.trim().split_once(' ')?;
    if scheme.eq_ignore_ascii_case("Bearer") {
        let trimmed = token.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    } else {
        None
    }
}

/// Extracts a Doorkeeper access token from a `laravel::http::Request`, checking:
/// 1. `Authorization: Bearer ...` header
/// 2. `access_token` query/input parameter
/// 3. `bearer_token` query/input parameter
#[must_use]
pub fn extract_bearer_token(request: &Request) -> Option<String> {
    if let Some(token) = request.bearer_token() {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }

    if let Some(query) = request.uri().query() {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if (k == "access_token" || k == "bearer_token") && !v.is_empty() {
                    return Some(percent_decode_simple(v));
                }
            }
        }
    }

    None
}

fn percent_decode_simple(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Database helpers (oauth_applications, oauth_access_tokens, oauth_access_grants)
// ---------------------------------------------------------------------------

fn civil_to_utc(dt: CivilDateTime) -> DateTime<Utc> {
    let naive = chrono::NaiveDate::from_ymd_opt(i32::from(dt.year()), u32::from(dt.month() as u8), u32::from(dt.day() as u8))
        .and_then(|d| {
            d.and_hms_nano_opt(
                u32::from(dt.hour() as u8),
                u32::from(dt.minute() as u8),
                u32::from(dt.second() as u8),
                u32::try_from(dt.subsec_nanosecond()).unwrap_or(0),
            )
        })
        .unwrap_or_default();
    DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc)
}

fn utc_to_civil(dt: DateTime<Utc>) -> CivilDateTime {
    use chrono::{Datelike, Timelike};
    let naive = dt.naive_utc();
    CivilDateTime::new(
        i16::try_from(naive.year()).unwrap_or(1970),
        i8::try_from(naive.month()).unwrap_or(1),
        i8::try_from(naive.day()).unwrap_or(1),
        i8::try_from(naive.hour()).unwrap_or(0),
        i8::try_from(naive.minute()).unwrap_or(0),
        i8::try_from(naive.second()).unwrap_or(0),
        i32::try_from(naive.nanosecond()).unwrap_or(0),
    )
    .unwrap_or_else(|_| CivilDateTime::constant(1970, 1, 1, 0, 0, 0, 0))
}

fn map_db_err(err: laravel::Error) -> OAuthError {
    OAuthError::Database(err.to_string())
}

fn row_to_application(row: &db::AnyRow) -> Result<OAuthApplication, OAuthError> {
    let created_at = row
        .try_get::<Option<CivilDateTime>>("created_at")
        .map_err(|e| OAuthError::Database(e.to_string()))?
        .map(civil_to_utc);
    let updated_at = row
        .try_get::<Option<CivilDateTime>>("updated_at")
        .map_err(|e| OAuthError::Database(e.to_string()))?
        .map(civil_to_utc);

    Ok(OAuthApplication {
        id: row.try_get("id").map_err(|e| OAuthError::Database(e.to_string()))?,
        name: row.try_get("name").map_err(|e| OAuthError::Database(e.to_string()))?,
        uid: row.try_get("uid").map_err(|e| OAuthError::Database(e.to_string()))?,
        secret: row.try_get("secret").map_err(|e| OAuthError::Database(e.to_string()))?,
        redirect_uri: row
            .try_get("redirect_uri")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        owner_id: row
            .try_get("owner_id")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        owner_type: row
            .try_get("owner_type")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        scopes: row
            .try_get("scopes")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        created_at,
        updated_at,
    })
}

fn row_to_access_token(row: &db::AnyRow) -> Result<OAuthAccessToken, OAuthError> {
    let created_at: CivilDateTime = row
        .try_get("created_at")
        .map_err(|e| OAuthError::Database(e.to_string()))?;
    let revoked_at = row
        .try_get::<Option<CivilDateTime>>("revoked_at")
        .map_err(|e| OAuthError::Database(e.to_string()))?
        .map(civil_to_utc);

    Ok(OAuthAccessToken {
        id: row.try_get("id").map_err(|e| OAuthError::Database(e.to_string()))?,
        resource_owner_id: row
            .try_get("resource_owner_id")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        application_id: row
            .try_get("application_id")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        token: row
            .try_get("token")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        refresh_token: row
            .try_get("refresh_token")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        expires_in: row
            .try_get("expires_in")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        revoked_at,
        created_at: civil_to_utc(created_at),
        scopes: row
            .try_get("scopes")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
    })
}

fn row_to_access_grant(row: &db::AnyRow) -> Result<OAuthAccessGrant, OAuthError> {
    let created_at: CivilDateTime = row
        .try_get("created_at")
        .map_err(|e| OAuthError::Database(e.to_string()))?;
    let revoked_at = row
        .try_get::<Option<CivilDateTime>>("revoked_at")
        .map_err(|e| OAuthError::Database(e.to_string()))?
        .map(civil_to_utc);

    Ok(OAuthAccessGrant {
        id: row.try_get("id").map_err(|e| OAuthError::Database(e.to_string()))?,
        resource_owner_id: row
            .try_get("resource_owner_id")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        application_id: row
            .try_get("application_id")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        token: row
            .try_get("token")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        expires_in: row
            .try_get("expires_in")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        redirect_uri: row
            .try_get("redirect_uri")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
        created_at: civil_to_utc(created_at),
        revoked_at,
        scopes: row
            .try_get("scopes")
            .map_err(|e| OAuthError::Database(e.to_string()))?,
    })
}

/// Looks up an application by its OAuth2 `uid` (`client_id`).
pub async fn find_application_by_uid(uid: &str) -> Result<Option<OAuthApplication>, OAuthError> {
    let row = db::query!(
        "SELECT id, name, uid, secret, redirect_uri, owner_id, owner_type, scopes, created_at, updated_at
         FROM oauth_applications WHERE uid = {uid} LIMIT 1"
    )
    .select_one()
    .await
    .map_err(map_db_err)?;

    row.as_ref().map(row_to_application).transpose()
}

/// Looks up an application by its primary key `id`.
pub async fn find_application_by_id(id: i32) -> Result<Option<OAuthApplication>, OAuthError> {
    let row = db::query!(
        "SELECT id, name, uid, secret, redirect_uri, owner_id, owner_type, scopes, created_at, updated_at
         FROM oauth_applications WHERE id = {id} LIMIT 1"
    )
    .select_one()
    .await
    .map_err(map_db_err)?;

    row.as_ref().map(row_to_application).transpose()
}

/// Verifies `client_id` + `client_secret` against `oauth_applications`.
pub async fn authenticate_client(
    client_id: &str,
    client_secret: &str,
) -> Result<OAuthApplication, OAuthError> {
    let app = find_application_by_uid(client_id)
        .await?
        .ok_or(OAuthError::InvalidClient)?;
    if !constant_time_eq(app.secret.as_bytes(), client_secret.as_bytes()) {
        return Err(OAuthError::InvalidClient);
    }
    Ok(app)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Looks up a bearer token row in `oauth_access_tokens` without checking revocation/expiry.
pub async fn find_access_token(token: &str) -> Result<Option<OAuthAccessToken>, OAuthError> {
    let row = db::query!(
        "SELECT id, resource_owner_id, application_id, token, refresh_token, expires_in, revoked_at, created_at, scopes
         FROM oauth_access_tokens WHERE token = {token} LIMIT 1"
    )
    .select_one()
    .await
    .map_err(map_db_err)?;

    row.as_ref().map(row_to_access_token).transpose()
}

/// Validates a bearer token string against `oauth_access_tokens` (checking existence,
/// non-revocation, expiration, and optional required scope).
pub async fn authenticate_bearer_token(
    token: &str,
    required_scope: Option<&str>,
) -> Result<OAuthAccessToken, OAuthError> {
    let access_token = find_access_token(token)
        .await?
        .ok_or(OAuthError::InvalidToken)?;

    if access_token.is_revoked() {
        return Err(OAuthError::RevokedToken);
    }
    let now = Utc::now();
    if access_token.is_expired(now) {
        return Err(OAuthError::ExpiredToken);
    }
    if let Some(scope) = required_scope {
        if !access_token.has_scope(scope) {
            return Err(OAuthError::InsufficientScope {
                required: scope.to_owned(),
            });
        }
    }

    Ok(access_token)
}

/// Authenticates an incoming [`Request`] using Doorkeeper's bearer token rules.
pub async fn authenticate_request(
    request: &Request,
    required_scope: Option<&str>,
) -> Result<OAuthAccessToken, OAuthError> {
    let token = extract_bearer_token(request).ok_or(OAuthError::MissingToken)?;
    authenticate_bearer_token(&token, required_scope).await
}

/// Creates a new authorization code grant in `oauth_access_grants`.
pub async fn create_access_grant(
    resource_owner_id: i32,
    application_id: i32,
    redirect_uri: &str,
    scopes: Option<&str>,
    expires_in: Option<i32>,
) -> Result<OAuthAccessGrant, OAuthError> {
    let token = generate_doorkeeper_token();
    let scopes_norm = normalize_and_validate_scopes(scopes)?;
    let ttl = expires_in.unwrap_or(AUTHORIZATION_CODE_EXPIRES_IN);
    let now = Utc::now();
    let now_civil = utc_to_civil(now);

    let res = db::query!(
        "INSERT INTO oauth_access_grants (resource_owner_id, application_id, token, expires_in, redirect_uri, created_at, scopes)
         VALUES ({resource_owner_id}, {application_id}, {token}, {ttl}, {redirect_uri}, {now_civil}, {scopes_norm})"
    )
    .insert()
    .await
    .map_err(map_db_err)?;

    let id = res
        .last_insert_id()
        .ok()
        .flatten()
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    Ok(OAuthAccessGrant {
        id,
        resource_owner_id,
        application_id,
        token,
        expires_in: ttl,
        redirect_uri: redirect_uri.to_owned(),
        created_at: now,
        revoked_at: None,
        scopes: Some(scopes_norm),
    })
}

/// Looks up an authorization code grant by `token`.
pub async fn find_access_grant(code: &str) -> Result<Option<OAuthAccessGrant>, OAuthError> {
    let row = db::query!(
        "SELECT id, resource_owner_id, application_id, token, expires_in, redirect_uri, created_at, revoked_at, scopes
         FROM oauth_access_grants WHERE token = {code} LIMIT 1"
    )
    .select_one()
    .await
    .map_err(map_db_err)?;

    row.as_ref().map(row_to_access_grant).transpose()
}

/// Issues a new access token (and refresh token when `with_refresh_token` is `true`)
/// in `oauth_access_tokens`.
pub async fn issue_access_token(
    resource_owner_id: Option<i32>,
    application_id: i32,
    scopes: Option<&str>,
    expires_in: Option<i32>,
    with_refresh_token: bool,
) -> Result<OAuthAccessToken, OAuthError> {
    let token = generate_doorkeeper_token();
    let refresh_token = with_refresh_token.then(generate_doorkeeper_token);
    let scopes_norm = normalize_and_validate_scopes(scopes)?;
    let ttl = expires_in.unwrap_or(ACCESS_TOKEN_EXPIRES_IN);
    let now = Utc::now();
    let now_civil = utc_to_civil(now);

    let res = db::query!(
        "INSERT INTO oauth_access_tokens (resource_owner_id, application_id, token, refresh_token, expires_in, created_at, scopes)
         VALUES ({resource_owner_id}, {application_id}, {token}, {refresh_token}, {ttl}, {now_civil}, {scopes_norm})"
    )
    .insert()
    .await
    .map_err(map_db_err)?;

    let id = res
        .last_insert_id()
        .ok()
        .flatten()
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    Ok(OAuthAccessToken {
        id,
        resource_owner_id,
        application_id,
        token,
        refresh_token,
        expires_in: Some(ttl),
        revoked_at: None,
        created_at: now,
        scopes: Some(scopes_norm),
    })
}

/// Exchanges an authorization code grant for an access + refresh token pair, revoking the grant.
pub async fn exchange_authorization_code(
    code: &str,
    application_id: i32,
    redirect_uri: &str,
) -> Result<OAuthAccessToken, OAuthError> {
    let grant = find_access_grant(code)
        .await?
        .ok_or(OAuthError::InvalidGrant)?;

    if grant.application_id != application_id {
        return Err(OAuthError::InvalidGrant);
    }
    if grant.redirect_uri != redirect_uri {
        return Err(OAuthError::InvalidRedirectUri);
    }
    if !grant.is_accessible(Utc::now()) {
        return Err(OAuthError::InvalidGrant);
    }

    let now_civil = utc_to_civil(Utc::now());
    let grant_id = grant.id;
    db::query!("UPDATE oauth_access_grants SET revoked_at = {now_civil} WHERE id = {grant_id}")
        .update()
        .await
        .map_err(map_db_err)?;

    issue_access_token(
        Some(grant.resource_owner_id),
        application_id,
        grant.scopes.as_deref(),
        Some(ACCESS_TOKEN_EXPIRES_IN),
        true,
    )
    .await
}

/// Refreshes an access token using a `refresh_token` belonging to `application_id`.
pub async fn refresh_access_token(
    refresh_token: &str,
    application_id: i32,
) -> Result<OAuthAccessToken, OAuthError> {
    let row = db::query!(
        "SELECT id, resource_owner_id, application_id, token, refresh_token, expires_in, revoked_at, created_at, scopes
         FROM oauth_access_tokens WHERE refresh_token = {refresh_token} AND application_id = {application_id} LIMIT 1"
    )
    .select_one()
    .await
    .map_err(map_db_err)?
    .ok_or(OAuthError::InvalidGrant)?;

    let existing = row_to_access_token(&row)?;
    if existing.is_revoked() {
        return Err(OAuthError::InvalidGrant);
    }

    let now_civil = utc_to_civil(Utc::now());
    let existing_id = existing.id;
    db::query!("UPDATE oauth_access_tokens SET revoked_at = {now_civil} WHERE id = {existing_id}")
        .update()
        .await
        .map_err(map_db_err)?;

    issue_access_token(
        existing.resource_owner_id,
        application_id,
        existing.scopes.as_deref(),
        Some(ACCESS_TOKEN_EXPIRES_IN),
        true,
    )
    .await
}

/// Revokes a single access token (or refresh token) by string value.
pub async fn revoke_token(token: &str) -> Result<bool, OAuthError> {
    let now_civil = utc_to_civil(Utc::now());
    let affected = db::query!(
        "UPDATE oauth_access_tokens SET revoked_at = {now_civil}
         WHERE (token = {token} OR refresh_token = {token}) AND revoked_at IS NULL"
    )
    .update()
    .await
    .map_err(map_db_err)?;

    Ok(affected > 0)
}

/// Revokes all active access tokens for `resource_owner_id` and `application_id`
/// (`Doorkeeper::AccessToken.revoke_all_for`).
pub async fn revoke_all_tokens_for(
    application_id: i32,
    resource_owner_id: i32,
) -> Result<u64, OAuthError> {
    let now_civil = utc_to_civil(Utc::now());
    db::query!(
        "UPDATE oauth_access_tokens SET revoked_at = {now_civil}
         WHERE application_id = {application_id} AND resource_owner_id = {resource_owner_id} AND revoked_at IS NULL"
    )
    .update()
    .await
    .map_err(map_db_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_parsing_and_validation() {
        assert_eq!(
            normalize_and_validate_scopes(None).unwrap(),
            "account"
        );
        assert_eq!(
            normalize_and_validate_scopes(Some("board  diary board")).unwrap(),
            "board diary"
        );
        assert!(matches!(
            normalize_and_validate_scopes(Some("admin")),
            Err(OAuthError::InvalidScope(_))
        ));
    }

    #[test]
    fn bearer_header_and_redirect_matching() {
        assert_eq!(
            extract_bearer_from_header("Bearer abc123"),
            Some("abc123")
        );
        assert_eq!(
            extract_bearer_from_header("bearer  xyz "),
            Some("xyz")
        );
        assert_eq!(extract_bearer_from_header("Basic abc"), None);

        let uris = "https://app.example.org/cb\nurn:ietf:wg:oauth:2.0:oob";
        assert!(redirect_uri_matches(uris, "https://app.example.org/cb"));
        assert!(redirect_uri_matches(uris, NATIVE_REDIRECT_URI));
        assert!(!redirect_uri_matches(uris, "https://evil.example.org/cb"));
    }
}
