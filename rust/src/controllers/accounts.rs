use std::path::Path;

use chrono::Utc;
use laravel::cookie::Cookie;
use laravel::db;
use laravel::http::{
    IntoResponse, Method, Redirect, Request, Response, StatusCode, UploadedFile,
};
use laravel::routing::Router;
use laravel::time::{Timestamp, ToSpan};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::controllers::common::{
    build_layout_context, current_account, query_param, render_view, require_account, slugify,
};
use crate::models::{
    Account, AccountPreferences, AccountRole, OauthApplication, UriValidator, User,
};
use crate::services::auth::{
    self, DEVISE_DEFAULT_COST, REMEMBER_FOR_SECONDS, clear_account_from_session,
    generate_token, hash_password_async, is_reset_password_valid, sign_remember_token,
    store_account_in_session, verify_password_async,
};
use crate::services::view_helpers::{HelperConfig, compute_avatar_url};

const REMEMBER_COOKIE_NAME: &str = "remember_account_token";
const TOTOZ_TYPE_COOKIE: &str = "totoz-type";
const TOTOZ_URL_COOKIE: &str = "totoz-url";
const STYLESHEET_COOKIE: &str = "stylesheet";

// =============================================================================
// Route registration
// =============================================================================

pub fn register_routes(route: &mut Router) {
    // Devise Sessions
    route.get("/compte/connexion", sessions_new);
    route.post("/compte/connexion", sessions_create);
    route.get("/compte/deconnexion", sessions_destroy);
    route.post("/compte/deconnexion", sessions_destroy);
    route.delete("/compte/deconnexion", sessions_destroy);

    // Devise Registrations
    route.get("/compte/inscription", registrations_new);
    route.post("/compte", registrations_create);
    route.get("/compte/modifier", registrations_edit);
    route.on(&[Method::PUT, Method::PATCH], "/compte", registrations_update);
    route.delete("/compte", registrations_destroy);

    // Devise Passwords (templates use /compte/password/*; support /compte/secret/* too)
    route.get("/compte/password/new", passwords_new);
    route.post("/compte/password", passwords_create);
    route.get("/compte/password/edit", passwords_edit);
    route.on(&[Method::PUT, Method::PATCH], "/compte/password", passwords_update);
    route.get("/compte/secret/new", passwords_new);
    route.post("/compte/secret", passwords_create);
    route.get("/compte/secret/edit", passwords_edit);
    route.on(&[Method::PUT, Method::PATCH], "/compte/secret", passwords_update);

    // Devise Confirmations
    route.get("/compte/confirmation/new", confirmations_new);
    route.post("/compte/confirmation", confirmations_create);
    route.get("/compte/confirmation", confirmations_show);

    // Devise Unlocks
    route.get("/compte/debloquage/new", unlocks_new);
    route.post("/compte/debloquage", unlocks_create);
    route.get("/compte/debloquage", unlocks_show);

    // Stylesheets
    route.get("/stylesheet/edit", stylesheets_edit);
    route.get("/stylesheet/modifier", stylesheets_edit);
    route.post("/stylesheet", stylesheets_create);
    route.on(&[Method::PUT, Method::PATCH], "/stylesheet", stylesheets_update);
    route.delete("/stylesheet", stylesheets_destroy);
}

// =============================================================================
// Shared input & auth helpers
// =============================================================================

fn devise_pepper() -> Option<String> {
    std::env::var("DEVISE_PEPPER")
        .ok()
        .or_else(|| std::env::var("REST_AUTH_SITE_KEY").ok())
        .filter(|s| !s.is_empty())
}

fn secret_key_base() -> String {
    std::env::var("SECRET_KEY_BASE")
        .or_else(|_| std::env::var("APP_KEY"))
        .unwrap_or_else(|_| "linuxfr-dev-secret-key".to_string())
}

fn val_str<'a>(root: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = root;
    for key in path {
        cur = cur.get(*key)?;
    }
    cur.as_str()
}

fn val_has(root: &Value, path: &[&str]) -> bool {
    let mut cur = root;
    for key in path {
        let Some(next) = cur.get(*key) else {
            return false;
        };
        cur = next;
    }
    true
}

fn val_bool(root: &Value, path: &[&str]) -> bool {
    let mut cur = root;
    for key in path {
        let Some(next) = cur.get(*key) else {
            return false;
        };
        cur = next;
    }
    match cur {
        Value::Bool(b) => *b,
        Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"),
        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        Value::Array(arr) => arr.iter().any(|item| match item {
            Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"),
            Value::Bool(b) => *b,
            _ => false,
        }),
        _ => false,
    }
}

fn partition_for_id(id: i32) -> (String, String, String) {
    let padded = format!("{:09}", id.max(0));
    (
        padded[6..9].to_string(),
        padded[3..6].to_string(),
        padded[0..3].to_string(),
    )
}

async fn unique_user_slug(base: &str) -> String {
    let clean = if base.is_empty() { "utilisateur" } else { base };
    let mut candidate = clean.to_string();
    let mut idx = 2usize;
    loop {
        let count: i64 = db::query!(
            "SELECT COUNT(*) FROM users WHERE cached_slug = {candidate}"
        )
        .scalar()
        .await
        .ok()
        .flatten()
        .unwrap_or(0);
        if count == 0 {
            return candidate;
        }
        candidate = format!("{clean}-{idx}");
        idx += 1;
    }
}

fn timestamp_to_utc(ts: Option<Timestamp>) -> Option<chrono::DateTime<Utc>> {
    ts.and_then(|t| chrono::DateTime::<Utc>::from_timestamp(t.as_second(), 0))
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn scan_contrib_stylesheets() -> Vec<Value> {
    let dir = Path::new("app/assets/stylesheets/contrib");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut list: Vec<Value> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("scss") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        list.push(json!({
            "name": stem,
            "url": format!("contrib/{stem}"),
            "image": format!("/stylesheets/contrib/{stem}.png"),
        }));
    }
    list.sort_by(|a, b| {
        let an = a.get("name").and_then(Value::as_str).unwrap_or("");
        let bn = b.get("name").and_then(Value::as_str).unwrap_or("");
        an.cmp(bn)
    });
    list
}

fn is_valid_stylesheet_choice(css: &str) -> bool {
    let trimmed = css.trim();
    if trimmed.is_empty() || trimmed.len() > Account::MAX_STYLESHEET_LEN {
        return false;
    }
    if trimmed == "mobile" {
        return true;
    }
    if let Some(stem) = trimmed.strip_prefix("contrib/") {
        return !stem.contains("..")
            && !stem.contains('/')
            && Path::new(&format!("app/assets/stylesheets/contrib/{stem}.scss")).is_file();
    }
    trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed.starts_with('/')
}

async fn build_account_edit_view_data(
    account: &Account,
    user: Option<&User>,
    request: &Request,
    public_url: &str,
    errors: Vec<String>,
) -> Value {
    let totoz_style = request
        .cookie(TOTOZ_TYPE_COOKIE)
        .unwrap_or_else(|| "inline".to_string());
    let totoz_source = request
        .cookie(TOTOZ_URL_COOKIE)
        .unwrap_or_else(|| "https://totoz.eu/img/".to_string());

    let uid = user.map(|u| u.id).unwrap_or(0);
    let helper_cfg = HelperConfig::default();
    let computed_avatar = user
        .map(|u| compute_avatar_url(u.id, u.avatar.as_deref(), u.custom_avatar_url.as_deref(), &helper_cfg))
        .unwrap_or_else(|| format!("{public_url}/images/default-avatar.svg"));

    // Authorized OAuth applications for _applications.html
    let aid = account.id;
    let auth_apps: Vec<OauthApplication> = db::query!(
        "SELECT DISTINCT a.* FROM oauth_applications a \
         INNER JOIN oauth_access_tokens t ON t.application_id = a.id \
         WHERE t.resource_owner_id = {aid} AND t.revoked_at IS NULL \
         ORDER BY a.name ASC"
    )
    .select_as::<OauthApplication>()
    .await
    .unwrap_or_default();

    let apps_json: Vec<Value> = auth_apps
        .into_iter()
        .map(|app| {
            json!({
                "id": app.id,
                "name": app.name,
                "created_at": app.created_at.map(|t| t.to_string()),
            })
        })
        .collect();

    let user_val = json!({
        "id": uid,
        "name": user.map(|u| u.display_name()).unwrap_or(&account.login),
        "slug": user.map(|u| u.cached_slug.as_str()).unwrap_or("0"),
        "cached_slug": user.map(|u| u.cached_slug.as_str()).unwrap_or("0"),
        "homesite": user.and_then(|u| u.homesite.as_deref()).unwrap_or(""),
        "jabber_id": user.and_then(|u| u.jabber_id.as_deref()).unwrap_or(""),
        "mastodon_url": user.and_then(|u| u.mastodon_url.as_deref()).unwrap_or(""),
        "signature": user.and_then(|u| u.signature.as_deref()).unwrap_or(""),
        "avatar": user.and_then(|u| u.avatar.as_deref()),
        "custom_avatar_url": user.and_then(|u| u.custom_avatar_url.as_deref()).unwrap_or(""),
        "avatar_url": computed_avatar,
    });

    json!({
        "id": account.id,
        "login": account.login,
        "email": account.email,
        "user": user_val,
        "show_email": account.has_preference(AccountPreferences::SHOW_EMAIL),
        "hide_avatar": account.has_preference(AccountPreferences::HIDE_AVATAR),
        "hide_signature": account.has_preference(AccountPreferences::HIDE_SIGNATURE),
        "show_negative_nodes": account.has_preference(AccountPreferences::SHOW_NEGATIVE_NODES),
        "news_on_home": account.has_preference(AccountPreferences::NEWS_ON_HOME),
        "diaries_on_home": account.has_preference(AccountPreferences::DIARIES_ON_HOME),
        "posts_on_home": account.has_preference(AccountPreferences::POSTS_ON_HOME),
        "polls_on_home": account.has_preference(AccountPreferences::POLLS_ON_HOME),
        "bookmarks_on_home": account.has_preference(AccountPreferences::BOOKMARKS_ON_HOME),
        "wiki_pages_on_home": account.has_preference(AccountPreferences::WIKI_PAGES_ON_HOME),
        "trackers_on_home": account.has_preference(AccountPreferences::TRACKERS_ON_HOME),
        "sort_by_date_on_home": account.has_preference(AccountPreferences::SORT_BY_DATE_ON_HOME),
        "board_in_sidebar": account.has_preference(AccountPreferences::BOARD_IN_SIDEBAR),
        "totoz_style": totoz_style,
        "totoz_source": totoz_source,
        "authorized_applications": apps_json,
        "errors": errors,
        "valid": errors.is_empty(),
    })
}

// =============================================================================
// 1. Devise::SessionsController
// =============================================================================

pub async fn sessions_new(request: Request) -> laravel::Result<Response> {
    if current_account(&request).await?.is_some() {
        return Ok(Redirect::to("/").into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Connexion".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.sessions.new",
        &ctx,
        json!({
            "controller_name": "sessions",
            "action_name": "new",
            "current_path": request.path(),
            "account": { "login": "" },
        }),
    )
}

pub async fn sessions_create(request: Request) -> laravel::Result<Response> {
    let input: Value = request.parse().unwrap_or(Value::Null);
    let login = val_str(&input, &["account", "login"])
        .unwrap_or("")
        .trim()
        .to_string();
    let password = val_str(&input, &["account", "password"]).unwrap_or("");
    let remember_me = val_bool(&input, &["account", "remember_me"]);

    let account = if login.is_empty() {
        None
    } else {
        Account::query().filter(Account::login.eq(&login)).first().await?
    };

    let pepper = devise_pepper();
    let valid_pw = match account.as_ref() {
        Some(acc) => verify_password_async(password, &acc.encrypted_password, pepper.as_deref()).await,
        None => false,
    };

    if let (Some(acc), true) = (account, valid_pw) {
        if !acc.is_active_for_authentication() {
            let mut ctx = build_layout_context(&request).await?;
            ctx.flash.insert("alert".to_string(), "Ce compte a été fermé.".to_string());
            ctx.titles = vec!["Connexion".to_string(), "LinuxFr.org".to_string()];
            return render_view(
                "devise.sessions.new",
                &ctx,
                json!({
                    "controller_name": "sessions",
                    "action_name": "new",
                    "current_path": request.path(),
                    "account": { "login": login },
                }),
            );
        }

        if acc.confirmed_at.is_none() {
            let mut ctx = build_layout_context(&request).await?;
            ctx.flash.insert(
                "alert".to_string(),
                "Vous devez confirmer votre compte avant de pouvoir vous connecter.".to_string(),
            );
            ctx.titles = vec!["Connexion".to_string(), "LinuxFr.org".to_string()];
            return render_view(
                "devise.sessions.new",
                &ctx,
                json!({
                    "controller_name": "sessions",
                    "action_name": "new",
                    "current_path": request.path(),
                    "account": { "login": login },
                }),
            );
        }

        // Update Devise :trackable columns
        let now = Timestamp::now();
        let ip = request.ip().to_string();
        let new_count = acc.sign_in_count.unwrap_or(0) + 1;
        let last_at = acc.current_sign_in_at;
        let last_ip = acc.current_sign_in_ip.clone();
        let aid = acc.id;
        let _ = db::query!(
            "UPDATE accounts SET sign_in_count = {new_count}, current_sign_in_at = {now}, last_sign_in_at = {last_at}, \
             current_sign_in_ip = {ip}, last_sign_in_ip = {last_ip}, updated_at = {now} WHERE id = {aid}"
        )
        .update()
        .await;

        let mut redirect_target = "/".to_string();
        if let Ok(session) = request.session() {
            store_account_in_session(&session, acc.id);
            if let Some(return_to) = session.get::<String>("account_return_to") {
                if !return_to.is_empty() && return_to.starts_with('/') {
                    redirect_target = return_to;
                }
                session.forget("account_return_to");
            }
            session.flash("notice", "Connecté(e) avec succès.");
        }

        let mut resp = Redirect::to(redirect_target).into_response();
        if remember_me {
            let _ = db::query!(
                "UPDATE accounts SET remember_created_at = {now} WHERE id = {aid}"
            )
            .update()
            .await;
            let salt = auth::authenticatable_salt(&acc.encrypted_password).unwrap_or("");
            let secret = secret_key_base();
            let token = sign_remember_token(acc.id, salt, Utc::now(), secret.as_bytes());
            resp = resp.with_cookie(
                Cookie::new(REMEMBER_COOKIE_NAME, token)
                    .max_age(REMEMBER_FOR_SECONDS.seconds()),
            );
        }
        return Ok(resp);
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.flash.insert("alert".to_string(), "Identifiant ou mot de passe incorrect.".to_string());
    ctx.titles = vec!["Connexion".to_string(), "LinuxFr.org".to_string()];
    let mut resp = render_view(
        "devise.sessions.new",
        &ctx,
        json!({
            "controller_name": "sessions",
            "action_name": "new",
            "current_path": request.path(),
            "account": { "login": login },
        }),
    )?;
    *resp.status_mut() = StatusCode::UNAUTHORIZED;
    Ok(resp)
}

pub async fn sessions_destroy(request: Request) -> laravel::Result<Response> {
    if let Ok(session) = request.session() {
        clear_account_from_session(&session);
        session.flash("notice", "Déconnecté(e) avec succès.");
    }
    Ok(Redirect::to("/")
        .into_response()
        .without_cookie(REMEMBER_COOKIE_NAME))
}

// =============================================================================
// 2. RegistrationsController
// =============================================================================

pub async fn registrations_new(request: Request) -> laravel::Result<Response> {
    if current_account(&request).await?.is_some() {
        return Ok(Redirect::to("/").into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Inscription".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.registrations.new",
        &ctx,
        json!({
            "controller_name": "registrations",
            "action_name": "new",
            "current_path": request.path(),
            "account": {
                "login": "",
                "email": "",
                "pot_de_miel": "",
                "errors": [],
            },
        }),
    )
}

pub async fn registrations_create(request: Request) -> laravel::Result<Response> {
    let input: Value = request.parse().unwrap_or(Value::Null);
    let honeypot = val_str(&input, &["account", "pot_de_miel"]).unwrap_or("");
    if !honeypot.trim().is_empty() {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }

    let login = val_str(&input, &["account", "login"])
        .unwrap_or("")
        .trim()
        .to_string();
    let email = val_str(&input, &["account", "email"])
        .unwrap_or("")
        .trim()
        .to_string();

    let mut errors: Vec<String> = Vec::new();
    if login.is_empty() {
        errors.push("Veuillez choisir un pseudo".to_string());
    } else if !Account::is_valid_login(&login) {
        errors.push("Le pseudo n’est pas valide".to_string());
    } else if Account::query().filter(Account::login.eq(&login)).first().await?.is_some() {
        errors.push("Ce pseudo est déjà pris".to_string());
    }

    if email.is_empty() {
        errors.push("Veuillez remplir l’adresse de courriel".to_string());
    } else if !Account::is_valid_email(&email) {
        errors.push("L’adresse de courriel n’est pas valide".to_string());
    } else if db::query!("SELECT COUNT(*) FROM accounts WHERE LOWER(email) = LOWER({email})")
        .scalar::<i64>()
        .await
        .ok()
        .flatten()
        .unwrap_or(0)
        > 0
    {
        errors.push("Cette adresse de courriel est déjà utilisée".to_string());
    }

    if errors.is_empty() {
        let raw_pw = generate_token(12);
        let pepper = devise_pepper();
        let encrypted = hash_password_async(&raw_pw, DEVISE_DEFAULT_COST, pepper.as_deref())
            .await
            .unwrap_or_default();
        let conf_token = generate_token(24);
        let now = Timestamp::now();
        let slug = unique_user_slug(&slugify(&login)).await;

        let uid = db::query!(
            "INSERT INTO users (name, cached_slug, created_at, updated_at) VALUES ({login}, {slug}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        let role = AccountRole::Visitor.as_str();
        let karma = Account::DEFAULT_KARMA;
        let prefs = AccountPreferences::LEGACY_HOME_MASK;
        let _ = db::query!(
            "INSERT INTO accounts (user_id, login, role, karma, nb_votes, email, encrypted_password, \
             confirmation_token, confirmation_sent_at, preferences, min_karma, max_karma, created_at, updated_at) \
             VALUES ({uid}, {login}, {role}, {karma}, 0, {email}, {encrypted}, {conf_token}, {now}, {prefs}, {karma}, {karma}, {now}, {now})"
        )
        .insert_returning_id()
        .await?;

        if let Ok(session) = request.session() {
            session.flash(
                "notice",
                "Un courriel contenant un lien de confirmation vous a été envoyé. Cliquez sur ce lien pour activer votre compte.",
            );
        }
        return Ok(Redirect::to("/").into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Inscription".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.registrations.new",
        &ctx,
        json!({
            "controller_name": "registrations",
            "action_name": "new",
            "current_path": request.path(),
            "account": {
                "login": login,
                "email": email,
                "pot_de_miel": "",
                "errors": errors,
                "valid": false,
            },
        }),
    )
}

pub async fn registrations_edit(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    let account_val = build_account_edit_view_data(
        &auth.account,
        auth.user.as_ref(),
        &request,
        &ctx.public_url,
        Vec::new(),
    )
    .await;

    let mut ctx_val = json!({});
    if let Some(m) = ctx_val.as_object_mut() {
        m.insert("controller_name".into(), json!("registrations"));
        m.insert("action_name".into(), json!("edit"));
        m.insert("current_path".into(), json!(request.path()));
        m.insert("account".into(), account_val.clone());
        m.insert("current_user".into(), account_val.get("user").cloned().unwrap_or(Value::Null));
    }

    ctx.titles = vec!["Paramétrer son compte".to_string(), "LinuxFr.org".to_string()];
    render_view("devise.registrations.edit", &ctx, ctx_val)
}

#[derive(Default, Deserialize, laravel::validation::Validate)]
struct AvatarUserUpload {
    #[serde(default)]
    avatar: Option<UploadedFile>,
}

#[derive(Default, Deserialize, laravel::validation::Validate)]
struct AvatarAccountUpload {
    #[serde(default)]
    user_attributes: Option<AvatarUserUpload>,
}

#[derive(Default, Deserialize, laravel::validation::Validate)]
#[validate(anyone)]
struct AvatarUploadForm {
    #[serde(default)]
    account: Option<AvatarAccountUpload>,
}

pub async fn registrations_update(request: Request) -> laravel::Result<Response> {
    let mut auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let upload_form = request.validate::<AvatarUploadForm>().await.ok();
    let uploaded_avatar = upload_form
        .and_then(|f| f.account)
        .and_then(|a| a.user_attributes)
        .and_then(|u| u.avatar);

    let mut errors: Vec<String> = Vec::new();
    let now = Timestamp::now();
    let aid = auth.account.id;
    let mut updated_anything = false;

    // 1. Account email / password form
    let has_email_or_pw = val_has(&input, &["account", "email"])
        || val_has(&input, &["account", "password"])
        || val_has(&input, &["account", "current_password"]);
    if has_email_or_pw {
        let email_in = val_str(&input, &["account", "email"])
            .unwrap_or(&auth.account.email)
            .trim()
            .to_string();
        let new_pw = val_str(&input, &["account", "password"]).unwrap_or("");
        let new_pw_conf = val_str(&input, &["account", "password_confirmation"]).unwrap_or("");
        let cur_pw = val_str(&input, &["account", "current_password"]).unwrap_or("");

        let pepper = devise_pepper();
        if cur_pw.is_empty()
            || !verify_password_async(cur_pw, &auth.account.encrypted_password, pepper.as_deref()).await
        {
            errors.push("Le mot de passe actuel est incorrect".to_string());
        }
        if email_in.is_empty() || !Account::is_valid_email(&email_in) {
            errors.push("L’adresse de courriel n’est pas valide".to_string());
        } else if email_in.to_lowercase() != auth.account.email.to_lowercase() {
            let dup = db::query!(
                "SELECT COUNT(*) FROM accounts WHERE LOWER(email) = LOWER({email_in}) AND id != {aid}"
            )
            .scalar::<i64>()
            .await?
            .unwrap_or(0);
            if dup > 0 {
                errors.push("Cette adresse de courriel est déjà utilisée".to_string());
            }
        }
        if !new_pw.is_empty() && new_pw != new_pw_conf {
            errors.push("La confirmation du mot de passe ne correspond pas".to_string());
        }

        if errors.is_empty() {
            if !new_pw.is_empty() {
                if let Ok(hashed) = hash_password_async(new_pw, DEVISE_DEFAULT_COST, pepper.as_deref()).await {
                    auth.account.encrypted_password = hashed.clone();
                    let _ = db::query!(
                        "UPDATE accounts SET email = {email_in}, encrypted_password = {hashed}, updated_at = {now} WHERE id = {aid}"
                    )
                    .update()
                    .await?;
                }
            } else {
                let _ = db::query!(
                    "UPDATE accounts SET email = {email_in}, updated_at = {now} WHERE id = {aid}"
                )
                .update()
                .await?;
            }
            auth.account.email = email_in;
            updated_anything = true;
        }
    }

    // 2. Avatar upload / custom_avatar_url
    if let Some(ref mut u) = auth.user {
        let uid = u.id;
        if let Some(file) = uploaded_avatar {
            let ext = file
                .extension()
                .or_else(|| file.client_extension())
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(ext.as_str(), "jpg" | "jpeg" | "gif" | "png" | "svg") {
                let (p3, p2, p1) = partition_for_id(uid);
                let dir = format!("uploads/avatars/{p3}/{p2}/{p1}");
                let filename = format!("avatar.{ext}");
                let full_path = format!("{dir}/{filename}");
                if let Ok(bytes) = file.bytes().await {
                    if tokio::fs::create_dir_all(&dir).await.is_ok()
                        && tokio::fs::write(&full_path, bytes).await.is_ok()
                    {
                        u.avatar = Some(filename.clone());
                        let _ = db::query!(
                            "UPDATE users SET avatar = {filename}, updated_at = {now} WHERE id = {uid}"
                        )
                        .update()
                        .await?;
                        updated_anything = true;
                    }
                }
            } else {
                errors.push("Format d’avatar non pris en charge (png, jpg, gif, svg)".to_string());
            }
        }
        if val_has(&input, &["account", "user_attributes", "custom_avatar_url"]) {
            let custom = val_str(&input, &["account", "user_attributes", "custom_avatar_url"])
                .and_then(|s| UriValidator::before_validation(Some(s), Some("https://")));
            u.custom_avatar_url = custom.clone();
            let _ = db::query!(
                "UPDATE users SET custom_avatar_url = {custom}, updated_at = {now} WHERE id = {uid}"
            )
            .update()
            .await?;
            updated_anything = true;
        }
    }

    // 3. Profile attributes & bitfield preferences
    if let Some(ref mut u) = auth.user {
        let uid = u.id;
        let has_profile_fields = val_has(&input, &["account", "user_attributes", "name"])
            || val_has(&input, &["account", "user_attributes", "homesite"])
            || val_has(&input, &["account", "user_attributes", "jabber_id"])
            || val_has(&input, &["account", "user_attributes", "mastodon_url"])
            || val_has(&input, &["account", "user_attributes", "signature"]);
        if has_profile_fields {
            let name = val_str(&input, &["account", "user_attributes", "name"])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let homesite = val_str(&input, &["account", "user_attributes", "homesite"])
                .and_then(|s| UriValidator::before_validation(Some(s), Some("http://")));
            let jabber_id = val_str(&input, &["account", "user_attributes", "jabber_id"])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let mastodon_url = val_str(&input, &["account", "user_attributes", "mastodon_url"])
                .and_then(|s| UriValidator::before_validation(Some(s), Some("https://")));
            let signature = val_str(&input, &["account", "user_attributes", "signature"])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            u.name = name.clone();
            u.homesite = homesite.clone();
            u.jabber_id = jabber_id.clone();
            u.mastodon_url = mastodon_url.clone();
            u.signature = signature.clone();
            let _ = db::query!(
                "UPDATE users SET name = {name}, homesite = {homesite}, jabber_id = {jabber_id}, \
                 mastodon_url = {mastodon_url}, signature = {signature}, updated_at = {now} WHERE id = {uid}"
            )
            .update()
            .await?;
            updated_anything = true;
        }
    }

    let pref_mapping: &[(&str, i32)] = &[
        ("show_email", AccountPreferences::SHOW_EMAIL),
        ("hide_avatar", AccountPreferences::HIDE_AVATAR),
        ("hide_signature", AccountPreferences::HIDE_SIGNATURE),
        ("show_negative_nodes", AccountPreferences::SHOW_NEGATIVE_NODES),
        ("news_on_home", AccountPreferences::NEWS_ON_HOME),
        ("diaries_on_home", AccountPreferences::DIARIES_ON_HOME),
        ("posts_on_home", AccountPreferences::POSTS_ON_HOME),
        ("polls_on_home", AccountPreferences::POLLS_ON_HOME),
        ("bookmarks_on_home", AccountPreferences::BOOKMARKS_ON_HOME),
        ("wiki_pages_on_home", AccountPreferences::WIKI_PAGES_ON_HOME),
        ("trackers_on_home", AccountPreferences::TRACKERS_ON_HOME),
        ("sort_by_date_on_home", AccountPreferences::SORT_BY_DATE_ON_HOME),
        ("board_in_sidebar", AccountPreferences::BOARD_IN_SIDEBAR),
    ];
    let mut pref_changed = false;
    for &(field, bit) in pref_mapping {
        if val_has(&input, &["account", field]) {
            let enabled = val_bool(&input, &["account", field]);
            auth.account.set_preference(bit, enabled);
            pref_changed = true;
        }
    }
    if pref_changed {
        let prefs = auth.account.preferences;
        let _ = db::query!(
            "UPDATE accounts SET preferences = {prefs}, updated_at = {now} WHERE id = {aid}"
        )
        .update()
        .await?;
        updated_anything = true;
    }

    let totoz_style_in = val_str(&input, &["account", "totoz_style"]).map(|s| s.trim().to_string());
    let totoz_source_in = val_str(&input, &["account", "totoz_source"]).map(|s| s.trim().to_string());
    if totoz_style_in.is_some() || totoz_source_in.is_some() {
        updated_anything = true;
    }

    if errors.is_empty() {
        if updated_anything {
            if let Ok(session) = request.session() {
                session.flash("notice", "Vos modifications ont été enregistrées.");
            }
        }
        let mut resp = Redirect::to("/compte/modifier").into_response();
        if let Some(ts) = totoz_style_in {
            resp = resp.with_cookie(Cookie::new(TOTOZ_TYPE_COOKIE, ts).max_age(3650.days()));
        }
        if let Some(tu) = totoz_source_in {
            resp = resp.with_cookie(Cookie::new(TOTOZ_URL_COOKIE, tu).max_age(3650.days()));
        }
        return Ok(resp);
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer vos modifications".to_string());
    let account_val = build_account_edit_view_data(
        &auth.account,
        auth.user.as_ref(),
        &request,
        &ctx.public_url,
        errors,
    )
    .await;
    ctx.titles = vec!["Paramétrer son compte".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.registrations.edit",
        &ctx,
        json!({
            "controller_name": "registrations",
            "action_name": "edit",
            "current_path": request.path(),
            "account": account_val.clone(),
            "current_user": account_val.get("user").cloned().unwrap_or(Value::Null),
        }),
    )
}

pub async fn registrations_destroy(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let aid = auth.account.id;
    let now = Timestamp::now();
    let inactive = AccountRole::Inactive.as_str();
    let _ = db::query!(
        "UPDATE accounts SET role = {inactive}, updated_at = {now} WHERE id = {aid}"
    )
    .update()
    .await?;

    if let Ok(session) = request.session() {
        clear_account_from_session(&session);
        session.flash("notice", "Votre compte a bien été fermé.");
    }
    Ok(Redirect::to("/")
        .into_response()
        .without_cookie(REMEMBER_COOKIE_NAME))
}

// =============================================================================
// 3. Devise::PasswordsController
// =============================================================================

pub async fn passwords_new(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Mot de passe oublié ?".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.passwords.new",
        &ctx,
        json!({
            "controller_name": "passwords",
            "action_name": "new",
            "current_path": request.path(),
            "account": { "email": "", "errors": [] },
        }),
    )
}

pub async fn passwords_create(request: Request) -> laravel::Result<Response> {
    let input: Value = request.parse().unwrap_or(Value::Null);
    let email = val_str(&input, &["account", "email"])
        .unwrap_or("")
        .trim()
        .to_string();

    let account: Option<Account> = if email.is_empty() {
        None
    } else {
        db::query!("SELECT * FROM accounts WHERE LOWER(email) = LOWER({email}) LIMIT 1")
            .select_one_as::<Account>()
            .await?
    };

    if let Some(acc) = account {
        if !acc.is_active_for_authentication() {
            let mut ctx = build_layout_context(&request).await?;
            ctx.titles = vec!["Mot de passe oublié ?".to_string(), "LinuxFr.org".to_string()];
            return render_view(
                "devise.passwords.new",
                &ctx,
                json!({
                    "controller_name": "passwords",
                    "action_name": "new",
                    "current_path": request.path(),
                    "account": {
                        "email": email,
                        "errors": ["Ce compte a été fermé."],
                    },
                }),
            );
        }
        let token = generate_token(24);
        let now = Timestamp::now();
        let aid = acc.id;
        let _ = db::query!(
            "UPDATE accounts SET reset_password_token = {token}, reset_password_sent_at = {now}, updated_at = {now} WHERE id = {aid}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash(
                "notice",
                "Vous allez recevoir dans quelques instants un courriel avec les instructions pour réinitialiser votre mot de passe.",
            );
        }
        return Ok(Redirect::to("/compte/connexion").into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Mot de passe oublié ?".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.passwords.new",
        &ctx,
        json!({
            "controller_name": "passwords",
            "action_name": "new",
            "current_path": request.path(),
            "account": {
                "email": email,
                "errors": ["Adresse de courriel introuvable"],
            },
        }),
    )
}

pub async fn passwords_edit(request: Request) -> laravel::Result<Response> {
    let token = query_param(&request, "reset_password_token").unwrap_or_default();
    if token.is_empty() {
        if let Ok(session) = request.session() {
            session.flash("alert", "Jeton de réinitialisation manquant.");
        }
        return Ok(Redirect::to("/compte/connexion").into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Changer de mot de passe".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.passwords.edit",
        &ctx,
        json!({
            "controller_name": "passwords",
            "action_name": "edit",
            "current_path": request.path(),
            "account": {
                "reset_password_token": token,
                "errors": [],
            },
        }),
    )
}

pub async fn passwords_update(request: Request) -> laravel::Result<Response> {
    let input: Value = request.parse().unwrap_or(Value::Null);
    let token = val_str(&input, &["account", "reset_password_token"])
        .unwrap_or("")
        .trim()
        .to_string();
    let password = val_str(&input, &["account", "password"]).unwrap_or("");
    let password_confirmation = val_str(&input, &["account", "password_confirmation"]).unwrap_or("");

    let mut errors: Vec<String> = Vec::new();
    let account = if token.is_empty() {
        None
    } else {
        Account::query()
            .filter(Account::reset_password_token.eq(Some(token.clone())))
            .first()
            .await?
    };

    if account.is_none() {
        errors.push("Jeton de réinitialisation invalide".to_string());
    } else if let Some(ref acc) = account {
        let sent_at = timestamp_to_utc(acc.reset_password_sent_at);
        if !is_reset_password_valid(sent_at, Utc::now()) {
            errors.push("Le jeton de réinitialisation a expiré".to_string());
        }
    }
    if password.is_empty() {
        errors.push("Le mot de passe est absent".to_string());
    } else if password != password_confirmation {
        errors.push("La confirmation du mot de passe ne correspond pas".to_string());
    }

    if errors.is_empty() {
        let acc = account.unwrap();
        let pepper = devise_pepper();
        if let Ok(hashed) = hash_password_async(password, DEVISE_DEFAULT_COST, pepper.as_deref()).await {
            let now = Timestamp::now();
            let aid = acc.id;
            let _ = db::query!(
                "UPDATE accounts SET encrypted_password = {hashed}, reset_password_token = NULL, reset_password_sent_at = NULL, updated_at = {now} WHERE id = {aid}"
            )
            .update()
            .await?;
            if let Ok(session) = request.session() {
                if acc.is_active_for_authentication() && acc.confirmed_at.is_some() {
                    store_account_in_session(&session, aid);
                }
                session.flash("notice", "Votre mot de passe a été modifié.");
            }
            return Ok(Redirect::to("/").into_response());
        }
        errors.push("Impossible de mettre à jour le mot de passe".to_string());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Changer de mot de passe".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.passwords.edit",
        &ctx,
        json!({
            "controller_name": "passwords",
            "action_name": "edit",
            "current_path": request.path(),
            "account": {
                "reset_password_token": token,
                "errors": errors,
            },
        }),
    )
}

// =============================================================================
// 4. Devise::ConfirmationsController
// =============================================================================

pub async fn confirmations_new(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Renvoyer les instructions de confirmation".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.confirmations.new",
        &ctx,
        json!({
            "controller_name": "confirmations",
            "action_name": "new",
            "current_path": request.path(),
            "account": { "email": "", "errors": [] },
        }),
    )
}

pub async fn confirmations_create(request: Request) -> laravel::Result<Response> {
    let input: Value = request.parse().unwrap_or(Value::Null);
    let email = val_str(&input, &["account", "email"])
        .unwrap_or("")
        .trim()
        .to_string();

    let account: Option<Account> = if email.is_empty() {
        None
    } else {
        db::query!("SELECT * FROM accounts WHERE LOWER(email) = LOWER({email}) LIMIT 1")
            .select_one_as::<Account>()
            .await?
    };

    if let Some(acc) = account {
        if acc.confirmed_at.is_some() {
            let mut ctx = build_layout_context(&request).await?;
            ctx.titles = vec!["Renvoyer les instructions de confirmation".to_string(), "LinuxFr.org".to_string()];
            return render_view(
                "devise.confirmations.new",
                &ctx,
                json!({
                    "controller_name": "confirmations",
                    "action_name": "new",
                    "current_path": request.path(),
                    "account": {
                        "email": email,
                        "errors": ["Ce compte a déjà été confirmé"],
                    },
                }),
            );
        }
        let token = generate_token(24);
        let now = Timestamp::now();
        let aid = acc.id;
        let _ = db::query!(
            "UPDATE accounts SET confirmation_token = {token}, confirmation_sent_at = {now}, updated_at = {now} WHERE id = {aid}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash(
                "notice",
                "Vous allez recevoir dans quelques instants un courriel avec les instructions pour confirmer votre compte.",
            );
        }
        return Ok(Redirect::to("/compte/connexion").into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Renvoyer les instructions de confirmation".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.confirmations.new",
        &ctx,
        json!({
            "controller_name": "confirmations",
            "action_name": "new",
            "current_path": request.path(),
            "account": {
                "email": email,
                "errors": ["Adresse de courriel introuvable"],
            },
        }),
    )
}

pub async fn confirmations_show(request: Request) -> laravel::Result<Response> {
    let token = query_param(&request, "confirmation_token").unwrap_or_default();
    let account = if token.is_empty() {
        None
    } else {
        Account::query()
            .filter(Account::confirmation_token.eq(Some(token)))
            .first()
            .await?
    };

    if let Some(acc) = account {
        let now = Timestamp::now();
        let aid = acc.id;
        let _ = db::query!(
            "UPDATE accounts SET confirmed_at = {now}, confirmation_token = NULL, updated_at = {now} WHERE id = {aid}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            if acc.is_active_for_authentication() {
                store_account_in_session(&session, aid);
            }
            session.flash("notice", "Votre compte a été confirmé.");
        }
        return Ok(Redirect::to("/").into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.flash.insert("alert".to_string(), "Jeton de confirmation invalide.".to_string());
    ctx.titles = vec!["Confirmation".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.confirmations.new",
        &ctx,
        json!({
            "controller_name": "confirmations",
            "action_name": "new",
            "current_path": request.path(),
            "account": { "email": "", "errors": ["Jeton de confirmation invalide"] },
        }),
    )
}

// =============================================================================
// 5. Devise::UnlocksController
// =============================================================================

pub async fn unlocks_new(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Renvoyer les instructions de déverrouillage".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.unlocks.new",
        &ctx,
        json!({
            "controller_name": "unlocks",
            "action_name": "new",
            "current_path": request.path(),
            "account": { "email": "", "errors": [] },
        }),
    )
}

pub async fn unlocks_create(request: Request) -> laravel::Result<Response> {
    let input: Value = request.parse().unwrap_or(Value::Null);
    let email = val_str(&input, &["account", "email"])
        .unwrap_or("")
        .trim()
        .to_string();
    let exists = !email.is_empty()
        && db::query!("SELECT COUNT(*) FROM accounts WHERE LOWER(email) = LOWER({email})")
            .scalar::<i64>()
            .await?
            .unwrap_or(0)
            > 0;

    if exists {
        if let Ok(session) = request.session() {
            session.flash(
                "notice",
                "Vous allez recevoir dans quelques instants un courriel avec les instructions pour déverrouiller votre compte.",
            );
        }
        return Ok(Redirect::to("/compte/connexion").into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Renvoyer les instructions de déverrouillage".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "devise.unlocks.new",
        &ctx,
        json!({
            "controller_name": "unlocks",
            "action_name": "new",
            "current_path": request.path(),
            "account": {
                "email": email,
                "errors": ["Adresse de courriel introuvable"],
            },
        }),
    )
}

pub async fn unlocks_show(request: Request) -> laravel::Result<Response> {
    if let Ok(session) = request.session() {
        session.flash("notice", "Votre compte a bien été déverrouillé.");
    }
    Ok(Redirect::to("/compte/connexion").into_response())
}

// =============================================================================
// 6. StylesheetsController
// =============================================================================

#[derive(Default, Deserialize, laravel::validation::Validate)]
#[validate(anyone)]
struct StylesheetUploadForm {
    #[serde(default)]
    uploaded_stylesheet: Option<UploadedFile>,
}

pub async fn stylesheets_edit(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    let stylesheets = scan_contrib_stylesheets();
    ctx.titles = vec!["Choisir une feuille de style".to_string(), "LinuxFr.org".to_string()];

    render_view(
        "stylesheets.edit",
        &ctx,
        json!({
            "controller_name": "stylesheets",
            "action_name": "edit",
            "current_path": request.path(),
            "stylesheets": stylesheets,
            "current": auth.account.stylesheet,
        }),
    )
}

pub async fn stylesheets_create(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let form = request.validate::<StylesheetUploadForm>().await.ok();
    let uploaded = form.and_then(|f| f.uploaded_stylesheet);

    let mut saved = false;
    if let Some(file) = uploaded {
        let ext = file
            .client_extension()
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "css" {
            let aid = auth.account.id;
            let (p3, p2, p1) = partition_for_id(aid);
            let dir = format!("uploads/stylesheets/{p3}/{p2}/{p1}");
            let fname = sanitize_filename(file.client_name());
            let clean_name = if fname.is_empty() { "custom.css".to_string() } else { fname };
            let full_path = format!("{dir}/{clean_name}");
            if let Ok(bytes) = file.bytes().await {
                if tokio::fs::create_dir_all(&dir).await.is_ok()
                    && tokio::fs::write(&full_path, bytes).await.is_ok()
                {
                    let now = Timestamp::now();
                    let _ = db::query!(
                        "UPDATE accounts SET uploaded_stylesheet = {clean_name}, updated_at = {now} WHERE id = {aid}"
                    )
                    .update()
                    .await?;
                    saved = true;
                }
            }
        }
    }

    if let Ok(session) = request.session() {
        if saved {
            session.flash("notice", "Feuille de style enregistrée");
        } else {
            session.flash("alert", "Erreur lors de l’enregistrement de la feuille de style");
        }
    }
    Ok(Redirect::to("/stylesheet/edit").into_response())
}

pub async fn stylesheets_update(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let css_session = val_str(&input, &["css_session"]).unwrap_or("");
    let stylesheet = val_str(&input, &["stylesheet"]).unwrap_or("").trim().to_string();

    if css_session == "current" {
        if let Ok(session) = request.session() {
            session.flash("notice", "Feuille de style définie pour cette session uniquement");
        }
        return Ok(Redirect::to("/stylesheet/edit")
            .into_response()
            .with_cookie((STYLESHEET_COOKIE, stylesheet)));
    }

    if is_valid_stylesheet_choice(&stylesheet) {
        let aid = auth.account.id;
        let now = Timestamp::now();
        let _ = db::query!(
            "UPDATE accounts SET stylesheet = {stylesheet}, uploaded_stylesheet = NULL, updated_at = {now} WHERE id = {aid}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash("notice", "Feuille de style enregistrée");
        }
    } else if let Ok(session) = request.session() {
        session.flash("alert", "Cette feuille de style n’est pas valide");
    }

    Ok(Redirect::to("/stylesheet/edit")
        .into_response()
        .without_cookie(STYLESHEET_COOKIE))
}

pub async fn stylesheets_destroy(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let aid = auth.account.id;
    let now = Timestamp::now();
    let _ = db::query!(
        "UPDATE accounts SET stylesheet = NULL, uploaded_stylesheet = NULL, updated_at = {now} WHERE id = {aid}"
    )
    .update()
    .await?;
    if let Ok(session) = request.session() {
        session.flash("notice", "Feuille de style par défaut");
    }
    Ok(Redirect::to("/stylesheet/edit")
        .into_response()
        .without_cookie(STYLESHEET_COOKIE))
}
