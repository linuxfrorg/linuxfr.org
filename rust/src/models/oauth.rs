use laravel::model::{BelongsTo, HasMany, model};
use laravel::time::Timestamp;

use super::accounts::Account;

/// Doorkeeper OAuth2 client application (`oauth_applications` table).
#[model(table = "oauth_applications")]
pub struct OauthApplication {
    pub id: i32,
    pub name: String,
    pub uid: String,
    #[serde(skip)]
    pub secret: String,
    pub redirect_uri: String,
    pub owner_id: i32,
    pub owner_type: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    #[default]
    pub scopes: String,

    #[belongs_to(foreign_key = "owner_id")]
    pub owner: BelongsTo<Account>,
    #[has_many(foreign_key = "application_id")]
    pub access_grants: HasMany<OauthAccessGrant>,
    #[has_many(foreign_key = "application_id")]
    pub access_tokens: HasMany<OauthAccessToken>,
}

impl OauthApplication {
    /// Returns the whitespace-separated scopes list.
    #[must_use]
    pub fn scope_list(&self) -> Vec<&str> {
        self.scopes.split_whitespace().collect()
    }
}

/// Doorkeeper OAuth2 authorization grant (`oauth_access_grants` table).
#[model(table = "oauth_access_grants")]
pub struct OauthAccessGrant {
    pub id: i32,
    pub resource_owner_id: i32,
    pub application_id: i32,
    #[serde(skip)]
    pub token: String,
    pub expires_in: i32,
    pub redirect_uri: String,
    pub created_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    pub scopes: Option<String>,

    #[belongs_to(foreign_key = "resource_owner_id")]
    pub resource_owner: BelongsTo<Account>,
    #[belongs_to(foreign_key = "application_id")]
    pub application: BelongsTo<OauthApplication>,
}

impl OauthAccessGrant {
    /// Returns whether the grant has been revoked.
    #[must_use]
    pub const fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// Returns whether the grant has expired at `now`.
    #[must_use]
    pub fn is_expired(&self, now: Timestamp) -> bool {
        now.as_second() > self.created_at.as_second() + i64::from(self.expires_in)
    }

    /// Returns whether the grant is neither revoked nor expired.
    #[must_use]
    pub fn is_accessible(&self, now: Timestamp) -> bool {
        !self.is_revoked() && !self.is_expired(now)
    }
}

/// Doorkeeper OAuth2 access token (`oauth_access_tokens` table).
#[model(table = "oauth_access_tokens")]
pub struct OauthAccessToken {
    pub id: i32,
    pub resource_owner_id: Option<i32>,
    pub application_id: i32,
    #[serde(skip)]
    pub token: String,
    #[serde(skip)]
    pub refresh_token: Option<String>,
    pub expires_in: Option<i32>,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub scopes: Option<String>,

    #[belongs_to(foreign_key = "resource_owner_id")]
    pub resource_owner: BelongsTo<Option<Account>>,
    #[belongs_to(foreign_key = "application_id")]
    pub application: BelongsTo<OauthApplication>,
}

impl OauthAccessToken {
    /// Returns whether the token has been revoked.
    #[must_use]
    pub const fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// Returns whether the token has expired at `now`.
    #[must_use]
    pub fn is_expired(&self, now: Timestamp) -> bool {
        let Some(expires_in) = self.expires_in else {
            return false;
        };
        now.as_second() > self.created_at.as_second() + i64::from(expires_in)
    }

    /// Returns whether the token is valid (not revoked and not expired).
    #[must_use]
    pub fn is_accessible(&self, now: Timestamp) -> bool {
        !self.is_revoked() && !self.is_expired(now)
    }
}
