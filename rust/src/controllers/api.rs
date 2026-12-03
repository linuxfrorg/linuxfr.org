use chrono::Utc;
use laravel::db;
use laravel::http::{IntoResponse, Json, Method, Redirect, Request, Response, StatusCode, header};
use laravel::redis;
use laravel::routing::{Params, Router};
use laravel::time::Timestamp;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};

use crate::controllers::common::{
    build_layout_context, error_404, query_param, render_view, require_account, slugify,
};
use crate::models::{
    Account, BoardMessage, BoardType, Diary, Link, News, NewsState, NewsVersion, Node,
    OauthApplication, Paragraph, Section, UriValidator, User,
};
use crate::services::oauth::{self, OAuthError};
use crate::services::pipeline::{self, PipelineContext};
use crate::services::truncator;

pub fn register_routes(route: &mut Router) {
    // Doorkeeper interactive authorization (session + CSRF protected)
    route.get("/api/oauth/authorize", oauth_authorize);
    route.post("/api/oauth/authorize", oauth_authorize_approve);
    route.delete("/api/oauth/authorize", oauth_authorize_deny);

    // User OAuth applications CRUD (session + CSRF protected)
    route.get("/api/applications", applications_index);
    route.get("/api/applications/new", applications_new);
    route.post("/api/applications", applications_create);
    route.get("/api/applications/{id}", applications_show);
    route.get("/api/applications/{id}/edit", applications_edit);
    route.on(&[Method::PUT, Method::PATCH], "/api/applications/{id}", applications_update);
    route.delete("/api/applications/{id}", applications_destroy);

    // Revoke authorized application tokens (session + CSRF protected)
    route.delete("/api/authorized_applications/{id}", authorized_applications_destroy);
}

/// Stateless OAuth2 token and API v1 endpoints registered outside `web` middleware
/// so external clients using client credentials or Bearer tokens are not blocked by CSRF.
pub fn register_stateless_routes(route: &mut Router) {
    route.post("/api/oauth/token", oauth_token);
    route.post("/api/oauth/revoke", oauth_revoke);
    route.get("/api/oauth/token/info", oauth_token_info);

    route.get("/api/v1/me", v1_me);
    route.post("/api/v1/board", v1_board_create);
    route.post("/api/v1/journaux", v1_diary_create);
    route.post("/api/v1/news", v1_news_create);
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn encode_query_component(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn append_query_params(base: &str, params: &[(&str, &str)]) -> String {
    let mut out = base.to_owned();
    let mut sep = if base.contains('?') { '&' } else { '?' };
    for (k, v) in params {
        if !v.is_empty() {
            out.push(sep);
            out.push_str(&encode_query_component(k));
            out.push('=');
            out.push_str(&encode_query_component(v));
            sep = '&';
        }
    }
    out
}

fn extract_nested<'a>(root: &'a Value, group: &str, field: &str) -> Option<&'a Value> {
    root.get(group)
        .and_then(|g| g.get(field))
        .or_else(|| root.get(field))
}

fn extract_str(root: &Value, group: &str, field: &str) -> Option<String> {
    extract_nested(root, group, field)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn param_str(request: &Request, body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| query_param(request, key))
}

fn oauth_json_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        Json(json!({
            "error": error,
            "error_description": description,
        })),
    )
        .into_response()
}

fn decode_basic_auth(header_val: &str) -> Option<(String, String)> {
    let encoded = header_val.trim().strip_prefix("Basic ")
        .or_else(|| header_val.trim().strip_prefix("basic "))?;
    let bytes = base64_decode(encoded.trim())?;
    let decoded = String::from_utf8(bytes).ok()?;
    let (id, secret) = decoded.split_once(':')?;
    Some((id.to_owned(), secret.to_owned()))
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

async fn authenticate_api_v1(
    request: &Request,
    required_scope: &str,
) -> Result<(oauth::OAuthAccessToken, Account), Response> {
    let token = match oauth::authenticate_request(request, Some(required_scope)).await {
        Ok(tok) => tok,
        Err(OAuthError::InsufficientScope { .. }) => {
            return Err((StatusCode::FORBIDDEN, Json(json!({ "error": "Forbidden" }))).into_response());
        }
        Err(_) => {
            return Err((StatusCode::UNAUTHORIZED, Json(json!({ "error": "Not authorized" }))).into_response());
        }
    };

    let Some(owner_id) = token.resource_owner_id else {
        return Err((StatusCode::UNAUTHORIZED, Json(json!({ "error": "Not authorized" }))).into_response());
    };
    let Ok(Some(account)) = Account::find(owner_id).await else {
        return Err((StatusCode::UNAUTHORIZED, Json(json!({ "error": "Not authorized" }))).into_response());
    };
    if !account.is_active_for_authentication() {
        return Err((StatusCode::UNAUTHORIZED, Json(json!({ "error": "Not authorized" }))).into_response());
    }
    Ok((token, account))
}

async fn render_oauth_error(request: &Request, description: &str) -> laravel::Result<Response> {
    let ctx = build_layout_context(request).await?;
    let mut resp = render_view(
        "doorkeeper.authorizations.error",
        &ctx,
        json!({
            "pre_auth": {
                "error_response": {
                    "body": {
                        "error_description": description,
                    }
                }
            }
        }),
    )?;
    *resp.status_mut() = StatusCode::BAD_REQUEST;
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Doorkeeper OAuth2 endpoints
// ---------------------------------------------------------------------------

pub async fn oauth_authorize(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_account(&request).await {
        return Ok(redir.into_response());
    }

    let client_id = query_param(&request, "client_id").unwrap_or_default();
    let redirect_uri = query_param(&request, "redirect_uri").unwrap_or_default();
    let response_type = query_param(&request, "response_type").unwrap_or_else(|| "code".to_string());
    let raw_scope = query_param(&request, "scope");
    let state = query_param(&request, "state").unwrap_or_default();

    let Some(app) = oauth::find_application_by_uid(&client_id)
        .await
        .ok()
        .flatten()
    else {
        return render_oauth_error(
            &request,
            "L’authentification du client a échoué en raison d’un client inconnu.",
        )
        .await;
    };

    if !oauth::redirect_uri_matches(&app.redirect_uri, &redirect_uri) {
        return render_oauth_error(
            &request,
            "L’adresse de redirection incluse n’est pas valide.",
        )
        .await;
    }

    if response_type != "code" {
        return render_oauth_error(
            &request,
            "Le serveur d’autorisation ne prend pas en charge ce type de réponse.",
        )
        .await;
    }

    let normalized_scope = match oauth::normalize_and_validate_scopes(raw_scope.as_deref()) {
        Ok(s) => s,
        Err(err) => return render_oauth_error(&request, &err.to_string()).await,
    };
    let scopes = oauth::parse_scopes(&normalized_scope);

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Autoriser une application".to_string(), "LinuxFr.org".to_string()];

    render_view(
        "doorkeeper.authorizations.new",
        &ctx,
        json!({
            "pre_auth": {
                "client": {
                    "id": app.id,
                    "name": app.name,
                    "uid": app.uid,
                },
                "redirect_uri": redirect_uri,
                "state": state,
                "response_type": response_type,
                "scope": normalized_scope,
                "scopes": scopes,
            }
        }),
    )
}

pub async fn oauth_authorize_approve(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let body: Value = request.parse().unwrap_or(Value::Null);
    let client_id = param_str(&request, &body, "client_id").unwrap_or_default();
    let redirect_uri = param_str(&request, &body, "redirect_uri").unwrap_or_default();
    let response_type = param_str(&request, &body, "response_type").unwrap_or_else(|| "code".to_string());
    let raw_scope = param_str(&request, &body, "scope");
    let state = param_str(&request, &body, "state").unwrap_or_default();

    let Some(app) = oauth::find_application_by_uid(&client_id)
        .await
        .ok()
        .flatten()
    else {
        return render_oauth_error(&request, "Client OAuth2 invalide.").await;
    };

    if !oauth::redirect_uri_matches(&app.redirect_uri, &redirect_uri) {
        return render_oauth_error(&request, "Adresse de redirection invalide.").await;
    }
    if response_type != "code" {
        return render_oauth_error(&request, "response_type non supporté.").await;
    }

    let grant = match oauth::create_access_grant(
        auth_acc.account.id,
        app.id,
        &redirect_uri,
        raw_scope.as_deref(),
        None,
    )
    .await
    {
        Ok(g) => g,
        Err(err) => return render_oauth_error(&request, &err.to_string()).await,
    };

    if redirect_uri == oauth::NATIVE_REDIRECT_URI {
        let ctx = build_layout_context(&request).await?;
        return render_view(
            "doorkeeper.authorizations.show",
            &ctx,
            json!({ "code": grant.token }),
        );
    }

    let target = append_query_params(&redirect_uri, &[("code", &grant.token), ("state", &state)]);
    Ok(Redirect::to(target).into_response())
}

pub async fn oauth_authorize_deny(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_account(&request).await {
        return Ok(redir.into_response());
    }
    let body: Value = request.parse().unwrap_or(Value::Null);
    let client_id = param_str(&request, &body, "client_id").unwrap_or_default();
    let redirect_uri = param_str(&request, &body, "redirect_uri").unwrap_or_default();
    let state = param_str(&request, &body, "state").unwrap_or_default();

    let Some(app) = oauth::find_application_by_uid(&client_id)
        .await
        .ok()
        .flatten()
    else {
        return render_oauth_error(&request, "Client OAuth2 invalide.").await;
    };
    if !oauth::redirect_uri_matches(&app.redirect_uri, &redirect_uri) {
        return render_oauth_error(&request, "Adresse de redirection invalide.").await;
    }

    if redirect_uri == oauth::NATIVE_REDIRECT_URI {
        return render_oauth_error(&request, "Le propriétaire de la ressource a refusé la demande.").await;
    }

    let target = append_query_params(
        &redirect_uri,
        &[("error", "access_denied"), ("state", &state)],
    );
    Ok(Redirect::to(target).into_response())
}

pub async fn oauth_token(request: Request) -> laravel::Result<Response> {
    let body: Value = request.parse().unwrap_or(Value::Null);

    let (client_id, client_secret) = request
        .header(header::AUTHORIZATION)
        .and_then(decode_basic_auth)
        .unwrap_or_else(|| {
            (
                param_str(&request, &body, "client_id").unwrap_or_default(),
                param_str(&request, &body, "client_secret").unwrap_or_default(),
            )
        });

    let app = match oauth::authenticate_client(&client_id, &client_secret).await {
        Ok(app) => app,
        Err(_) => {
            return Ok(oauth_json_error(
                StatusCode::UNAUTHORIZED,
                "invalid_client",
                "Client authentication failed due to unknown client, no client authentication included, or unsupported authentication method.",
            ));
        }
    };

    let grant_type = param_str(&request, &body, "grant_type").unwrap_or_default();
    let token_res = match grant_type.as_str() {
        "authorization_code" => {
            let code = param_str(&request, &body, "code").unwrap_or_default();
            let redirect_uri = param_str(&request, &body, "redirect_uri").unwrap_or_default();
            oauth::exchange_authorization_code(&code, app.id, &redirect_uri).await
        }
        "refresh_token" => {
            let refresh_token = param_str(&request, &body, "refresh_token").unwrap_or_default();
            oauth::refresh_access_token(&refresh_token, app.id).await
        }
        "client_credentials" => {
            let scope = param_str(&request, &body, "scope");
            oauth::issue_access_token(
                None,
                app.id,
                scope.as_deref(),
                Some(oauth::ACCESS_TOKEN_EXPIRES_IN),
                false,
            )
            .await
        }
        _ => {
            return Ok(oauth_json_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "The authorization grant type is not supported by the authorization server.",
            ));
        }
    };

    match token_res {
        Ok(tok) => Ok((StatusCode::OK, Json(tok.to_token_response())).into_response()),
        Err(OAuthError::InvalidRedirectUri) => Ok(oauth_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "The provided redirect_uri does not match the authorization grant.",
        )),
        Err(OAuthError::InvalidScope(s)) => Ok(oauth_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_scope",
            &format!("Unsupported scope: {s}"),
        )),
        Err(_) => Ok(oauth_json_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "The provided authorization grant is invalid, expired, or revoked.",
        )),
    }
}

pub async fn oauth_revoke(request: Request) -> laravel::Result<Response> {
    let body: Value = request.parse().unwrap_or(Value::Null);
    if let Some((client_id, client_secret)) = request.header(header::AUTHORIZATION).and_then(decode_basic_auth) {
        if oauth::authenticate_client(&client_id, &client_secret).await.is_err() {
            return Ok(oauth_json_error(
                StatusCode::UNAUTHORIZED,
                "invalid_client",
                "Invalid client credentials.",
            ));
        }
    }
    if let Some(token) = param_str(&request, &body, "token") {
        let _ = oauth::revoke_token(&token).await;
    }
    Ok((StatusCode::OK, Json(json!({}))).into_response())
}

pub async fn oauth_token_info(request: Request) -> laravel::Result<Response> {
    let token = match oauth::authenticate_request(&request, None).await {
        Ok(tok) => tok,
        Err(_) => {
            return Ok((StatusCode::UNAUTHORIZED, Json(json!({ "error": "Not authorized" }))).into_response());
        }
    };
    let app_uid = oauth::find_application_by_id(token.application_id)
        .await
        .ok()
        .flatten()
        .map(|a| a.uid)
        .unwrap_or_default();

    let expires_in_seconds = token.expires_in.map(|ttl| {
        let elapsed = (Utc::now() - token.created_at).num_seconds();
        (i64::from(ttl) - elapsed).max(0)
    });
    let scopes = token
        .scopes
        .as_deref()
        .map(oauth::parse_scopes)
        .unwrap_or_else(|| vec![oauth::DEFAULT_SCOPE.to_string()]);

    Ok((
        StatusCode::OK,
        Json(json!({
            "resource_owner_id": token.resource_owner_id,
            "scopes": scopes,
            "expires_in_seconds": expires_in_seconds,
            "application": { "uid": app_uid },
            "created_at": token.created_at.timestamp(),
        })),
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// User OAuth Applications CRUD
// ---------------------------------------------------------------------------

pub async fn applications_index(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Mes applications pour l’API".to_string(), "LinuxFr.org".to_string()];

    let apps = OauthApplication::query()
        .filter(OauthApplication::owner_id.eq(auth_acc.account.id))
        .order_by(OauthApplication::id.desc())
        .get()
        .await?;
    render_view("api.applications.index", &ctx, json!({ "applications": apps }))
}

pub async fn applications_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_account(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Ajouter une nouvelle application".to_string(), "LinuxFr.org".to_string()];
    render_view("api.applications.new", &ctx, json!({ "application": {} }))
}

pub async fn applications_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let name = extract_str(&input, "doorkeeper_application", "name")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let redirect_uri = extract_str(&input, "doorkeeper_application", "redirect_uri")
        .unwrap_or_default()
        .trim()
        .to_owned();

    if name.is_empty() || redirect_uri.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.titles = vec!["Ajouter une nouvelle application".to_string(), "LinuxFr.org".to_string()];
        return render_view(
            "api.applications.new",
            &ctx,
            json!({
                "application": {
                    "name": name,
                    "redirect_uri": redirect_uri,
                    "errors": ["Nom et adresse de redirection obligatoires"],
                }
            }),
        );
    }

    let (uid, secret) = oauth::generate_client_credentials();
    let app = OauthApplication::create()
        .name(name)
        .uid(uid)
        .secret(secret)
        .redirect_uri(redirect_uri)
        .owner_id(auth_acc.account.id)
        .owner_type(Some("Account".to_string()))
        .scopes(String::new())
        .await?;

    Ok(Redirect::to(format!("/api/applications/{}", app.id)).into_response())
}

pub async fn applications_show(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(app) = OauthApplication::query()
        .filter(OauthApplication::id.eq(id) & OauthApplication::owner_id.eq(auth_acc.account.id))
        .first()
        .await?
    else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![format!("Application {}", app.name), "LinuxFr.org".to_string()];
    render_view(
        "api.applications.show",
        &ctx,
        json!({
            "application": {
                "id": app.id,
                "name": app.name,
                "uid": app.uid,
                "secret": app.secret,
                "redirect_uri": app.redirect_uri,
            }
        }),
    )
}

pub async fn applications_edit(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(app) = OauthApplication::query()
        .filter(OauthApplication::id.eq(id) & OauthApplication::owner_id.eq(auth_acc.account.id))
        .first()
        .await?
    else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier cette application".to_string(), "LinuxFr.org".to_string()];
    render_view("api.applications.edit", &ctx, json!({ "application": app }))
}

pub async fn applications_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(app) = OauthApplication::query()
        .filter(OauthApplication::id.eq(id) & OauthApplication::owner_id.eq(auth_acc.account.id))
        .first()
        .await?
    else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let name = extract_str(&input, "doorkeeper_application", "name")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let redirect_uri = extract_str(&input, "doorkeeper_application", "redirect_uri")
        .unwrap_or_default()
        .trim()
        .to_owned();

    if name.is_empty() || redirect_uri.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.titles = vec!["Modifier cette application".to_string(), "LinuxFr.org".to_string()];
        return render_view(
            "api.applications.edit",
            &ctx,
            json!({
                "application": {
                    "id": app.id,
                    "name": name,
                    "redirect_uri": redirect_uri,
                    "errors": ["Nom et adresse de redirection obligatoires"],
                }
            }),
        );
    }

    let aid = app.id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE oauth_applications SET name = {name}, redirect_uri = {redirect_uri}, updated_at = {now} WHERE id = {aid}"
    )
    .update()
    .await?;

    Ok(Redirect::to(format!("/api/applications/{aid}")).into_response())
}

pub async fn applications_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let deleted = OauthApplication::query()
        .filter(OauthApplication::id.eq(id) & OauthApplication::owner_id.eq(auth_acc.account.id))
        .delete()
        .await?;
    if deleted == 0 {
        return Ok(error_404());
    }
    Ok(Redirect::to("/api/applications").into_response())
}

pub async fn authorized_applications_destroy(
    Params(id): Params<i32>,
    request: Request,
) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let _ = oauth::revoke_all_tokens_for(id, auth_acc.account.id).await;
    Ok(Redirect::to("/compte/modifier")
        .with("notice", "L’autorisation a bien été révoquée")
        .into_response())
}

// ---------------------------------------------------------------------------
// API v1 endpoints
// ---------------------------------------------------------------------------

pub async fn v1_me(request: Request) -> laravel::Result<Response> {
    let (_token, account) = match authenticate_api_v1(&request, "account").await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    Ok(Json(account).into_response())
}

pub async fn v1_board_create(request: Request) -> laravel::Result<Response> {
    let (token, account) = match authenticate_api_v1(&request, "board").await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let body: Value = request.parse().unwrap_or(Value::Null);
    let obj_type_raw = param_str(&request, &body, "object_type").unwrap_or_else(|| "Free".to_string());
    let board_type = BoardType::from_str_name(&obj_type_raw).unwrap_or(BoardType::Free);
    let object_id = body
        .get("object_id")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .map(|n| n as i32);
    let message = param_str(&request, &body, "message").unwrap_or_default();

    let news = if board_type == BoardType::News {
        if let Some(nid) = object_id {
            News::find(nid).await?
        } else {
            None
        }
    } else {
        None
    };
    let plonked = redis::exists(format!("plonk/{}", account.id))
        .await
        .unwrap_or(false);

    if !BoardMessage::creatable_by(board_type, Some(&account), news.as_ref(), plonked) {
        return Ok(Json(json!({ "error": "You cannot post on this board" })).into_response());
    }

    if message.trim().is_empty() {
        return Ok(Json(json!({ "error": "Message cannot be blank" })).into_response());
    }

    let user = if let Some(uid) = account.user_id {
        User::find(uid).await?
    } else {
        None
    };
    let user_name = match board_type {
        BoardType::Free => account.login.clone(),
        _ => user
            .as_ref()
            .map_or_else(|| account.login.clone(), |u| u.display_name().to_owned()),
    };
    let user_url = user
        .as_ref()
        .map(|u| format!("/users/{}", u.cached_slug))
        .unwrap_or_default();
    let app_name = oauth::find_application_by_id(token.application_id)
        .await
        .ok()
        .flatten()
        .map(|a| a.name)
        .unwrap_or_default();

    let msg_id = redis::incr(BoardMessage::ID_COUNTER_KEY, 1).await? as i64;
    let msg_key = BoardMessage::msg_key(msg_id);
    let chan_key = BoardMessage::chan_key(board_type, object_id);
    let now_ts = Timestamp::now().as_second().to_string();
    let clean_msg = BoardMessage::remove_control_chars(&message);
    let clean_ua = BoardMessage::remove_control_chars(&app_name);

    let mut conn = redis::default_connection()?;
    let _: () = redis::Commands::hset_multiple(
        &mut conn,
        &msg_key,
        &[
            ("msg", clean_msg.as_str()),
            ("ua", clean_ua.as_str()),
            ("user", user_name.as_str()),
            ("url", user_url.as_str()),
            ("date", now_ts.as_str()),
        ],
    )
    .await?;
    redis::lpush(&chan_key, msg_id).await?;
    let overflow = redis::lrange(&chan_key, BoardMessage::NB_MSG_PER_CHAN as isize, -1).await?;
    for old_id in overflow {
        let _ = redis::del(format!("boards/msg/{old_id}")).await;
    }
    let _: () = redis::Commands::ltrim(
        &mut conn,
        &chan_key,
        0,
        (BoardMessage::NB_MSG_PER_CHAN - 1) as isize,
    )
    .await?;

    Ok(Json(json!({ "id": msg_id })).into_response())
}

pub async fn v1_diary_create(request: Request) -> laravel::Result<Response> {
    let (_token, account) = match authenticate_api_v1(&request, "diary").await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    if !Diary::creatable_by(&account) {
        return Ok(Json(json!({ "error": "You don’t have enough karma to post a diary" })).into_response());
    }

    let body_input: Value = request.parse().unwrap_or(Value::Null);
    let title = param_str(&request, &body_input, "title")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let wiki_body = param_str(&request, &body_input, "wiki_body").unwrap_or_default();

    if title.is_empty() || title.chars().count() > Diary::MAX_TITLE_LEN || wiki_body.trim().is_empty() {
        return Ok(Json(json!({ "error": "Invalid diary parameters" })).into_response());
    }

    let html_body = pipeline::render_async(&wiki_body, &PipelineContext::default()).await;
    let truncated = truncator::lf_truncate(&html_body, 150);
    let mut slug = slugify(&title);
    if slug.is_empty() {
        slug = format!("journal-{}", Timestamp::now().as_second());
    }
    let now = Timestamp::now();

    let diary = Diary::create()
        .title(title)
        .cached_slug(slug)
        .owner_id(account.user_id)
        .body(Some(html_body))
        .wiki_body(Some(wiki_body))
        .truncated_body(Some(truncated))
        .await?;

    let did = diary.id;
    let uid = account.user_id;
    let interest = Node::compute_interest_value(0, 2, now);
    db::query!(
        "INSERT INTO nodes (content_id, content_type, user_id, public, cc_licensed, score, interest, comments_count, created_at, updated_at) \
         VALUES ({did}, 'Diary', {uid}, 1, 1, 0, {interest}, 0, {now}, {now})"
    )
    .insert()
    .await?;

    Ok(Json(diary).into_response())
}

pub async fn v1_news_create(request: Request) -> laravel::Result<Response> {
    let (_token, account) = match authenticate_api_v1(&request, "news").await {
        Ok(pair) => pair,
        Err(resp) => return Ok(resp),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = param_str(&request, &input, "title")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let section_id = input
        .get("section_id")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .map(|n| n as i32);
    let wiki_body = param_str(&request, &input, "wiki_body").unwrap_or_default();
    let wiki_second_part = param_str(&request, &input, "wiki_second_part").unwrap_or_default();
    let message = param_str(&request, &input, "message").unwrap_or_default();

    let mut errors: Vec<&str> = Vec::new();
    if title.is_empty() || title.chars().count() > News::MAX_TITLE_LEN {
        errors.push("Invalid title");
    }
    if wiki_body.trim().is_empty() {
        errors.push("Body cannot be blank");
    }
    let sid = match section_id {
        Some(id) if Section::find(id).await?.is_some() => id,
        _ => {
            errors.push("Invalid section");
            0
        }
    };
    if !errors.is_empty() {
        return Ok(Json(json!({ "error": errors })).into_response());
    }

    let user = if let Some(uid) = account.user_id {
        User::find(uid).await?
    } else {
        None
    };
    let author_name = user
        .as_ref()
        .map_or_else(|| account.login.clone(), |u| u.display_name().to_owned());

    let html_body = pipeline::wikify_ndm(
        &pipeline::render_async(&wiki_body, &PipelineContext::default()).await,
    );
    let html_second = if wiki_second_part.trim().is_empty() {
        String::new()
    } else {
        pipeline::wikify_ndm(
            &pipeline::render_async(&wiki_second_part, &PipelineContext::with_toc()).await,
        )
    };
    let mut slug = slugify(&title);
    if slug.is_empty() {
        slug = format!("news-{}", Timestamp::now().as_second());
    }
    let now = Timestamp::now();

    let news = News::create()
        .state(NewsState::Candidate)
        .title(title.clone())
        .cached_slug(slug)
        .section_id(sid)
        .author_name(author_name.clone())
        .author_email(account.email.clone())
        .body(Some(html_body))
        .second_part(Some(html_second))
        .submitted_at(Some(now))
        .await?;

    let nid = news.id;
    let uid = account.user_id;
    db::query!(
        "INSERT INTO nodes (content_id, content_type, user_id, public, cc_licensed, score, interest, comments_count, created_at, updated_at) \
         VALUES ({nid}, 'News', {uid}, 0, 1, 0, 0, 0, {now}, {now})"
    )
    .insert()
    .await?;

    let mut pos = 1_i32;
    for chunk in Paragraph::split_body(&wiki_body) {
        let html = pipeline::render_async(chunk.trim_end(), &PipelineContext::default()).await;
        Paragraph::create()
            .news_id(nid)
            .position(Some(pos))
            .second_part(Some(false))
            .body(Some(html))
            .wiki_body(Some(chunk.trim_end().to_owned()))
            .await?;
        pos += 1;
    }
    for chunk in Paragraph::split_body(&wiki_second_part) {
        let html = pipeline::render_async(chunk.trim_end(), &PipelineContext::default()).await;
        Paragraph::create()
            .news_id(nid)
            .position(Some(pos))
            .second_part(Some(true))
            .body(Some(html))
            .wiki_body(Some(chunk.trim_end().to_owned()))
            .await?;
        pos += 1;
    }

    let mut link_strings = Vec::new();
    if let Some(links_val) = input.get("links_attributes") {
        let iter_vals: Vec<&Value> = match links_val {
            Value::Array(arr) => arr.iter().collect(),
            Value::Object(obj) => obj.values().collect(),
            _ => Vec::new(),
        };
        for lv in iter_vals {
            let l_title = lv.get("title").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            let l_url_raw = lv.get("url").and_then(Value::as_str).unwrap_or("").trim();
            let l_lang = lv.get("lang").and_then(Value::as_str).unwrap_or("fr").to_owned();
            if l_title.is_empty() || l_url_raw.is_empty() {
                continue;
            }
            if let Some(norm) = UriValidator::before_validation(Some(l_url_raw), None) {
                let final_url = UriValidator::after_validation(Some(&norm)).unwrap_or(norm);
                let created = Link::create()
                    .news_id(nid)
                    .title(l_title)
                    .url(final_url.clone())
                    .lang(l_lang)
                    .await?;
                let _ = redis::set(Link::url_redis_key(created.id), &final_url).await;
                link_strings.push(created.to_string());
            }
        }
    }

    let section_title = Section::find(sid)
        .await?
        .map_or_else(String::new, |s| s.title);
    NewsVersion::create()
        .news_id(nid)
        .user_id(uid)
        .version(Some(1))
        .title(Some(format!("{section_title} : {title}")))
        .body(Some(wiki_body))
        .second_part(Some(wiki_second_part))
        .links(Some(link_strings.join("\n")))
        .await?;

    if !message.trim().is_empty() {
        let user_url = user
            .as_ref()
            .map(|u| format!("/users/{}", u.cached_slug))
            .unwrap_or_default();
        let msg_id = redis::incr(BoardMessage::ID_COUNTER_KEY, 1).await? as i64;
        let msg_key = BoardMessage::msg_key(msg_id);
        let chan_key = BoardMessage::chan_key(BoardType::News, Some(nid));
        let now_ts = now.as_second().to_string();
        let clean_msg = BoardMessage::remove_control_chars(&message);
        let mut conn = redis::default_connection()?;
        let _: () = redis::Commands::hset_multiple(
            &mut conn,
            &msg_key,
            &[
                ("msg", clean_msg.as_str()),
                ("ua", ""),
                ("user", author_name.as_str()),
                ("url", user_url.as_str()),
                ("date", now_ts.as_str()),
            ],
        )
        .await?;
        redis::lpush(&chan_key, msg_id).await?;
    }

    Ok(Json(news).into_response())
}
