use laravel::db;
use laravel::http::{IntoResponse, Method, Redirect, Request, Response};
use laravel::redis;
use laravel::routing::{Params, Router};
use laravel::time::{Timestamp, today};
use serde_json::{Value, json};

use crate::controllers::common::{
    AuthenticatedAccount, PaginationData, build_layout_context, error_404, page_param,
    query_param, render_view, require_admin, slugify,
};
use crate::models::{
    Account, AccountPreferences, AccountRole, Banner, BoardMessage, BoardType, Category, Forum,
    ForumState, FriendSite, ImageProxy, Log, LogoKeys, OauthApplication, Page,
    Response as CannedResponse, Section, SectionState, User,
};
use crate::services::auth as auth_svc;

const ACCOUNTS_PER_PAGE: i64 = 25;
const APPS_PER_PAGE: i64 = 25;

pub fn register_routes(route: &mut Router) {
    route.get("/admin", index);
    route.get("/admin/debug", debug);

    // Accounts
    route.get("/admin/comptes", accounts_index);
    route.on(&[Method::PUT, Method::PATCH], "/admin/comptes/{id}", accounts_update);
    route.delete("/admin/comptes/{id}", accounts_destroy);
    route.post("/admin/comptes/{id}/password", accounts_password);
    route.post("/admin/comptes/{id}/karma", accounts_karma);

    route.post("/admin/comptes/{account_id}/maintainer", maintainers_create);
    route.delete("/admin/comptes/{account_id}/maintainer", maintainers_destroy);
    route.post("/admin/comptes/{account_id}/moderator", moderators_create);
    route.delete("/admin/comptes/{account_id}/moderator", moderators_destroy);
    route.post("/admin/comptes/{account_id}/editor", editors_create);
    route.delete("/admin/comptes/{account_id}/editor", editors_destroy);
    route.post("/admin/comptes/{account_id}/admin", admins_create);
    route.delete("/admin/comptes/{account_id}/admin", admins_destroy);

    // Responses
    route.get("/admin/reponses", responses_index);
    route.get("/admin/reponses/new", responses_new);
    route.post("/admin/reponses", responses_create);
    route.get("/admin/reponses/{id}/edit", responses_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/reponses/{id}", responses_update);
    route.delete("/admin/reponses/{id}", responses_destroy);

    // Sections
    route.get("/admin/sections", sections_index);
    route.get("/admin/sections/new", sections_new);
    route.post("/admin/sections", sections_create);
    route.get("/admin/sections/{id}/edit", sections_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/sections/{id}", sections_update);
    route.delete("/admin/sections/{id}", sections_destroy);

    // Forums
    route.get("/admin/forums", forums_index);
    route.get("/admin/forums/new", forums_new);
    route.post("/admin/forums", forums_create);
    route.get("/admin/forums/{id}/edit", forums_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/forums/{id}", forums_update);
    route.delete("/admin/forums/{id}", forums_destroy);
    route.post("/admin/forums/{id}/archive", forums_archive);
    route.post("/admin/forums/{id}/reopen", forums_reopen);
    route.post("/admin/forums/{id}/lower", forums_lower);
    route.post("/admin/forums/{id}/higher", forums_higher);

    // Categories
    route.get("/admin/categories", categories_index);
    route.get("/admin/categories/new", categories_new);
    route.post("/admin/categories", categories_create);
    route.get("/admin/categories/{id}/edit", categories_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/categories/{id}", categories_update);
    route.delete("/admin/categories/{id}", categories_destroy);

    // Banners
    route.get("/admin/bannieres", banners_index);
    route.get("/admin/bannieres/new", banners_new);
    route.post("/admin/bannieres", banners_create);
    route.get("/admin/bannieres/{id}/edit", banners_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/bannieres/{id}", banners_update);
    route.delete("/admin/bannieres/{id}", banners_destroy);

    // Logo & Stylesheet
    route.get("/admin/logo", logos_show);
    route.post("/admin/logo", logos_create);
    route.get("/admin/stylesheet", stylesheets_show);
    route.post("/admin/stylesheet", stylesheets_create);

    // Friend sites
    route.get("/admin/sites_amis", friend_sites_index);
    route.get("/admin/sites_amis/new", friend_sites_new);
    route.post("/admin/sites_amis", friend_sites_create);
    route.get("/admin/sites_amis/{id}/edit", friend_sites_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/sites_amis/{id}", friend_sites_update);
    route.delete("/admin/sites_amis/{id}", friend_sites_destroy);
    route.post("/admin/sites_amis/{id}/lower", friend_sites_lower);
    route.post("/admin/sites_amis/{id}/higher", friend_sites_higher);

    // Pages
    route.get("/admin/pages", pages_index);
    route.get("/admin/pages/new", pages_new);
    route.post("/admin/pages", pages_create);
    route.get("/admin/pages/{id}/edit", pages_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/pages/{id}", pages_update);
    route.delete("/admin/pages/{id}", pages_destroy);

    // OAuth Applications
    route.get("/admin/applications", applications_index);
    route.get("/admin/applications/{id}", applications_show);
    route.get("/admin/applications/{id}/edit", applications_edit);
    route.on(&[Method::PUT, Method::PATCH], "/admin/applications/{id}", applications_update);
    route.delete("/admin/applications/{id}", applications_destroy);

    // Blocked images
    route.get("/admin/images", images_index);
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

async fn post_amr_notification(message: &str) {
    let Ok(id) = redis::incr(BoardMessage::ID_COUNTER_KEY, 1).await else { return };
    let msg_key = BoardMessage::msg_key(id as i64);
    let chan_key = BoardMessage::chan_key(BoardType::Amr, None);
    let now_ts = Timestamp::now().as_second().to_string();
    let wrapped = format!("<b>{}</b>", BoardMessage::remove_control_chars(message));

    if let Ok(mut conn) = redis::default_connection() {
        let _: Result<(), _> = redis::Commands::hset_multiple(
            &mut conn,
            &msg_key,
            &[
                ("msg", wrapped.as_str()),
                ("ua", ""),
                ("user", "Notification"),
                ("url", ""),
                ("date", now_ts.as_str()),
            ],
        )
        .await;
        let _ = redis::lpush(&chan_key, id as i64).await;
        if let Ok(overflow) = redis::lrange(&chan_key, BoardMessage::NB_MSG_PER_CHAN as isize, -1).await {
            for old_id in overflow {
                let _ = redis::del(format!("boards/msg/{old_id}")).await;
            }
        }
        let _: Result<(), _> = redis::Commands::ltrim(
            &mut conn,
            &chan_key,
            0,
            (BoardMessage::NB_MSG_PER_CHAN - 1) as isize,
        )
        .await;
    }
}

fn actor_display(auth_acc: &AuthenticatedAccount) -> (&str, &str) {
    let name = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let slug = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
    (name, slug)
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

fn extract_bool(root: &Value, group: &str, field: &str) -> bool {
    let Some(val) = extract_nested(root, group, field) else {
        return false;
    };
    if let Some(b) = val.as_bool() {
        return b;
    }
    if let Some(n) = val.as_i64() {
        return n != 0;
    }
    if let Some(s) = val.as_str() {
        return matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes");
    }
    false
}

fn is_preview_mode(input: &Value) -> bool {
    input.get("commit").and_then(Value::as_str) == Some("Prévisualiser")
}

async fn refresh_banners_redis() {
    let _ = redis::del(Banner::REDIS_LIST_KEY).await;
    if let Ok(active) = Banner::active_list().await {
        for b in active {
            let _ = redis::rpush(Banner::REDIS_LIST_KEY, b.id).await;
        }
    }
}

async fn find_section_by_param(raw: &str) -> laravel::Result<Option<Section>> {
    if let Ok(id) = raw.parse::<i32>() {
        if let Some(s) = Section::find(id).await? {
            return Ok(Some(s));
        }
    }
    Section::query().filter(Section::cached_slug.eq(raw)).first().await
}

async fn find_forum_by_param(raw: &str) -> laravel::Result<Option<Forum>> {
    if let Ok(id) = raw.parse::<i32>() {
        if let Some(f) = Forum::find(id).await? {
            return Ok(Some(f));
        }
    }
    Forum::query().filter(Forum::cached_slug.eq(raw)).first().await
}

async fn find_page_by_param(raw: &str) -> laravel::Result<Option<Page>> {
    if let Some(p) = Page::query().filter(Page::slug.eq(Some(raw.to_owned()))).first().await? {
        return Ok(Some(p));
    }
    if let Ok(id) = raw.parse::<i32>() {
        return Page::find(id).await;
    }
    Ok(None)
}

async fn inactivate_account(account: &Account, actor: &AuthenticatedAccount) -> laravel::Result<()> {
    let aid = account.id;
    let new_prefs = account.preferences & !AccountPreferences::SHOW_EMAIL;
    let now = Timestamp::now();
    db::query!(
        "UPDATE accounts SET role = 'inactive', preferences = {new_prefs}, updated_at = {now} WHERE id = {aid}"
    )
    .update()
    .await?;

    if let Some(uid) = account.user_id {
        db::query!(
            "UPDATE users SET homesite = NULL, jabber_id = NULL, mastodon_url = NULL, updated_at = {now} WHERE id = {uid}"
        )
        .update()
        .await?;
    }

    let _ = Log::create()
        .account_id(aid)
        .user_id(actor.account.user_id)
        .description(Some("Compte désactivé".to_string()))
        .await;

    let (uname, uslug) = actor_display(actor);
    post_amr_notification(&format!(
        "Le compte {} /users/{} a été désactivé par {uname} /users/{uslug}",
        account.login, account.login
    ))
    .await;
    Ok(())
}

async fn change_account_role(
    account_id: i32,
    new_role: AccountRole,
    grant: bool,
    role_label: &str,
    request: &Request,
) -> laravel::Result<Response> {
    let auth_acc = match require_admin(request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(account) = Account::find(account_id).await? else {
        return Ok(error_404());
    };
    if !account.is_active_for_authentication() {
        return Ok(Redirect::to("/admin/comptes")
            .with("alert", "Impossible de modifier le rôle d’un compte inactif")
            .into_response());
    }

    let target_role = if grant { new_role } else { AccountRole::Visitor };
    let role_str = target_role.as_str();
    let now = Timestamp::now();
    db::query!("UPDATE accounts SET role = {role_str}, updated_at = {now} WHERE id = {account_id}")
        .update()
        .await?;

    let (uname, uslug) = actor_display(&auth_acc);
    let desc = if grant {
        format!("Nouveau rôle\u{00a0}: {role_label}")
    } else {
        format!("Rôle retiré\u{00a0}: {role_label}")
    };
    let _ = Log::create()
        .account_id(account_id)
        .user_id(auth_acc.account.user_id)
        .description(Some(desc.clone()))
        .await;

    let action_phrase = if grant { "a reçu le rôle" } else { "a perdu le rôle" };
    post_amr_notification(&format!(
        "Le compte {} /users/{} {action_phrase} {role_label} par {uname} /users/{uslug}",
        account.login, account.login
    ))
    .await;

    let user_slug = if let Some(uid) = account.user_id {
        User::find(uid)
            .await?
            .map_or_else(|| account.login.clone(), |u| u.cached_slug)
    } else {
        account.login.clone()
    };
    Ok(Redirect::to(format!("/users/{user_slug}"))
        .with("notice", desc)
        .into_response())
}

// ---------------------------------------------------------------------------
// Dashboard & Debug
// ---------------------------------------------------------------------------

pub async fn index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Administration".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.index", &ctx, json!({}))
}

pub async fn debug(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Administration".to_string(), "LinuxFr.org".to_string()];

    let env = std::env::var("APP_ENV")
        .or_else(|_| std::env::var("RAILS_ENV"))
        .unwrap_or_else(|_| "production".to_string());
    let root_path = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let git_revision = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let pid = std::process::id();

    let redis_info = match redis::get("__ping_check__").await {
        Ok(_) => "OK".to_string(),
        Err(e) => format!("Erreur: {e}"),
    };
    let db_info = match db::query!("SELECT VERSION()").scalar::<String>().await {
        Ok(Some(v)) => format!("OK ({v})"),
        Ok(None) => "OK".to_string(),
        Err(e) => format!("Erreur: {e}"),
    };

    render_view(
        "admin.debug",
        &ctx,
        json!({
            "env": env,
            "root_path": root_path,
            "git_revision": git_revision,
            "pid": pid,
            "redis_info": redis_info,
            "db_info": db_info,
        }),
    )
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

pub async fn accounts_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les derniers comptes créés".to_string(), "LinuxFr.org".to_string()];

    let login_filter = query_param(&request, "login").unwrap_or_default();
    let date_filter = query_param(&request, "date").unwrap_or_default();
    let ip_filter = query_param(&request, "ip").unwrap_or_default();
    let email_filter = query_param(&request, "email").unwrap_or_default();
    let inactive_filter = query_param(&request, "inactive").unwrap_or_default();

    let mut q = Account::query();
    if !login_filter.is_empty() {
        q = q.filter(Account::login.starts_with(&login_filter));
    }
    if !date_filter.is_empty() {
        if let Ok(parsed_date) = date_filter.parse::<laravel::time::civil::Date>() {
            if let Ok(start_zdt) = parsed_date.to_zoned_datetime(laravel::time::tz::TimeZone::UTC) {
                let s_ts = start_zdt.timestamp();
                if let Ok(e_ts) = Timestamp::from_second(s_ts.as_second() + 86_399) {
                    q = q.filter(Account::created_at.ge(Some(s_ts)) & Account::created_at.le(Some(e_ts)));
                }
            }
        }
    }
    if !ip_filter.is_empty() {
        q = q.filter(
            Account::current_sign_in_ip.starts_with(&ip_filter)
                | Account::last_sign_in_ip.starts_with(&ip_filter),
        );
    }
    if !email_filter.is_empty() {
        q = q.filter(Account::email.contains(&email_filter));
    }
    if !inactive_filter.is_empty() {
        q = q.filter(Account::role.eq(AccountRole::Inactive));
    }

    let total_count = q.clone().count().await? as i64;
    let page = page_param(&request);
    let offset = ((page - 1) * ACCOUNTS_PER_PAGE).max(0) as u64;
    let raw_accounts = q
        .order_by(Account::created_at.desc())
        .limit(ACCOUNTS_PER_PAGE as u64)
        .offset(offset)
        .get()
        .await?;

    let today_date = today();
    let mut accounts = Vec::with_capacity(raw_accounts.len());
    for acc in &raw_accounts {
        let plonked = redis::exists(format!("plonk/{}", acc.id)).await.unwrap_or(false);
        let blocked = redis::exists(format!("block/{}", acc.id)).await.unwrap_or(false);
        let user_val = if let Some(uid) = acc.user_id {
            if let Some(u) = User::find(uid).await? {
                let comments_count: i64 = db::query!("SELECT COUNT(*) FROM comments WHERE user_id = {uid}")
                    .scalar().await?.unwrap_or(0);
                let pub_comments: i64 = db::query!("SELECT COUNT(*) FROM comments WHERE user_id = {uid} AND state = 'published'")
                    .scalar().await?.unwrap_or(0);
                let nodes_count: i64 = db::query!("SELECT COUNT(*) FROM nodes WHERE user_id = {uid}")
                    .scalar().await?.unwrap_or(0);
                let vis_nodes: i64 = db::query!("SELECT COUNT(*) FROM nodes WHERE user_id = {uid} AND public = 1")
                    .scalar().await?.unwrap_or(0);
                let tags_count: i64 = db::query!("SELECT COUNT(*) FROM taggings WHERE user_id = {uid}")
                    .scalar().await?.unwrap_or(0);
                let vis_tags: i64 = db::query!("SELECT COUNT(*) FROM taggings INNER JOIN tags ON tags.id = taggings.tag_id WHERE taggings.user_id = {uid} AND tags.public = 1")
                    .scalar().await?.unwrap_or(0);
                let news_versions_count: i64 = db::query!("SELECT COUNT(*) FROM news_versions WHERE user_id = {uid}")
                    .scalar().await?.unwrap_or(0);
                let wiki_versions_count: i64 = db::query!("SELECT COUNT(*) FROM wiki_versions WHERE user_id = {uid}")
                    .scalar().await?.unwrap_or(0);
                json!({
                    "id": u.id,
                    "name": u.display_name(),
                    "slug": u.cached_slug,
                    "cached_slug": u.cached_slug,
                    "homesite": u.homesite,
                    "jabber_id": u.jabber_id,
                    "mastodon_url": u.mastodon_url,
                    "comments_count": comments_count,
                    "published_comments_count": pub_comments,
                    "nodes_count": nodes_count,
                    "visible_nodes_count": vis_nodes,
                    "tags_count": tags_count,
                    "visible_tags_count": vis_tags,
                    "news_versions_count": news_versions_count,
                    "wiki_versions_count": wiki_versions_count,
                })
            } else {
                json!({ "id": uid, "name": acc.login, "slug": acc.login, "cached_slug": acc.login })
            }
        } else {
            json!({ "id": 0, "name": acc.login, "slug": acc.login, "cached_slug": acc.login })
        };

        accounts.push(json!({
            "id": acc.id,
            "user_id": acc.user_id,
            "login": acc.login,
            "email": acc.email,
            "karma": acc.karma,
            "role": acc.role.as_str(),
            "inactive": !acc.is_active_for_authentication(),
            "editor": acc.is_editor(),
            "maintainer": acc.is_maintainer(),
            "moderator": acc.is_moderator(),
            "admin": acc.is_admin(),
            "plonked": plonked,
            "blocked": blocked,
            "current_sign_in_ip": acc.current_sign_in_ip,
            "last_sign_in_ip": acc.last_sign_in_ip,
            "created_at": acc.created_at.map(|t| t.to_string()),
            "display_last_seen_on": acc.display_last_seen_on(today_date),
            "user": user_val,
        }));
    }

    let pagination = PaginationData::build(&request.full_url_without_query(["page"]), page, total_count, ACCOUNTS_PER_PAGE);

    render_view(
        "admin.accounts.index",
        &ctx,
        json!({
            "accounts": accounts,
            "login": login_filter,
            "date": date_filter,
            "ip": ip_filter,
            "email": email_filter,
            "inactive": inactive_filter,
            "pagination": pagination,
        }),
    )
}

pub async fn accounts_password(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(account) = Account::find(id).await? else {
        return Ok(error_404());
    };
    let token = auth_svc::generate_token(32);
    let now = Timestamp::now();
    let aid = account.id;
    db::query!(
        "UPDATE accounts SET reset_password_token = {token}, reset_password_sent_at = {now} WHERE id = {aid}"
    )
    .update()
    .await?;

    Ok(Redirect::to("/admin/comptes")
        .with("notice", "Instructions pour changer le mot de passe envoyées")
        .into_response())
}

pub async fn accounts_karma(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut account) = Account::find(id).await? else {
        return Ok(error_404());
    };

    let input: Value = request.parse().unwrap_or(Value::Null);
    let nb = input
        .get("karma")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(50) as i32;

    account.apply_karma(nb);
    let k = account.karma;
    let min_k = account.min_karma;
    let max_k = account.max_karma;
    let aid = account.id;
    db::query!("UPDATE accounts SET karma = {k}, min_karma = {min_k}, max_karma = {max_k} WHERE id = {aid}")
        .update()
        .await?;

    let _ = Log::create()
        .account_id(aid)
        .user_id(auth_acc.account.user_id)
        .description(Some(format!("{} a donné {nb} points de karma", auth_acc.account.login)))
        .await;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le compte {} /users/{} a reçu {nb} points de karma par {uname} /users/{uslug}",
        account.login, account.login
    ))
    .await;

    let user_slug = if let Some(uid) = account.user_id {
        User::find(uid)
            .await?
            .map_or_else(|| account.login.clone(), |u| u.cached_slug)
    } else {
        account.login.clone()
    };
    Ok(Redirect::to(format!("/users/{user_slug}")).into_response())
}

pub async fn accounts_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(account) = Account::find(id).await? else {
        return Ok(error_404());
    };
    let back_to = request
        .header("referer")
        .filter(|r| r.starts_with('/'))
        .unwrap_or("/admin/comptes")
        .to_owned();

    if !account.is_active_for_authentication() {
        let now = Timestamp::now();
        let aid = account.id;
        db::query!("UPDATE accounts SET role = 'visitor', updated_at = {now} WHERE id = {aid}")
            .update()
            .await?;
        let _ = Log::create()
            .account_id(aid)
            .user_id(auth_acc.account.user_id)
            .description(Some("Compte réactivé".to_string()))
            .await;
        let (uname, uslug) = actor_display(&auth_acc);
        post_amr_notification(&format!(
            "Le compte {} /users/{} a été réactivé par {uname} /users/{uslug}",
            account.login, account.login
        ))
        .await;
        Ok(Redirect::to(back_to).with("notice", "Compte réactivé").into_response())
    } else {
        inactivate_account(&account, &auth_acc).await?;
        Ok(Redirect::to(back_to).with("notice", "Compte désactivé").into_response())
    }
}

pub async fn accounts_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(account) = Account::find(id).await? else {
        return Ok(error_404());
    };
    inactivate_account(&account, &auth_acc).await?;
    Ok(Redirect::to("/admin/comptes")
        .with("notice", "Compte désactivé")
        .into_response())
}

pub async fn maintainers_create(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Maintainer, true, "mainteneur", &request).await
}
pub async fn maintainers_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Maintainer, false, "mainteneur", &request).await
}
pub async fn moderators_create(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Moderator, true, "modérateur", &request).await
}
pub async fn moderators_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Moderator, false, "modérateur", &request).await
}
pub async fn editors_create(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Editor, true, "animateur", &request).await
}
pub async fn editors_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Editor, false, "animateur", &request).await
}
pub async fn admins_create(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Admin, true, "admin", &request).await
}
pub async fn admins_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    change_account_role(id, AccountRole::Admin, false, "admin", &request).await
}

// ---------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------

pub async fn responses_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Réponses de refus".to_string(), "LinuxFr.org".to_string()];
    let responses = CannedResponse::query().order_by(CannedResponse::id.asc()).get().await?;
    render_view("admin.responses.index", &ctx, json!({ "responses": responses }))
}

pub async fn responses_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouvelle réponse".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.responses.new", &ctx, json!({ "response": {} }))
}

pub async fn responses_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "response", "title").unwrap_or_default().trim().to_owned();
    let content = extract_str(&input, "response", "content");

    if title.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette réponse".to_string());
        return render_view(
            "admin.responses.new",
            &ctx,
            json!({ "response": { "title": title, "content": content, "errors": ["Le titre est obligatoire"] } }),
        );
    }

    CannedResponse::create()
        .title(title.clone())
        .content(content)
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La réponse de refus {title} /admin/reponses a été créée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/reponses")
        .with("notice", "Nouvelle réponse créée.")
        .into_response())
}

pub async fn responses_edit(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(response) = CannedResponse::find(id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier une réponse".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.responses.edit", &ctx, json!({ "response": response }))
}

pub async fn responses_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(response) = CannedResponse::find(id).await? else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "response", "title").unwrap_or_default().trim().to_owned();
    let content = extract_str(&input, "response", "content");

    if title.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette réponse".to_string());
        return render_view(
            "admin.responses.edit",
            &ctx,
            json!({ "response": { "id": response.id, "title": title, "content": content, "errors": ["Le titre est obligatoire"] } }),
        );
    }

    let rid = response.id;
    db::query!("UPDATE responses SET title = {title}, content = {content} WHERE id = {rid}")
        .update()
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La réponse de refus {title} /admin/reponses a été modifiée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/reponses")
        .with("notice", "Réponse mise à jour.")
        .into_response())
}

pub async fn responses_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(response) = CannedResponse::find(id).await? else {
        return Ok(error_404());
    };
    CannedResponse::query().filter(CannedResponse::id.eq(response.id)).delete().await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La réponse de refus {} /admin/reponses a été supprimée par {uname} /users/{uslug}",
        response.title
    ))
    .await;
    Ok(Redirect::to("/admin/reponses")
        .with("notice", "Réponse supprimée")
        .into_response())
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

pub async fn sections_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les sections".to_string(), "LinuxFr.org".to_string()];
    let raw = Section::query().order_by(Section::title.asc()).get().await?;
    let sections: Vec<Value> = raw
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title,
                "slug": s.cached_slug,
                "cached_slug": s.cached_slug,
                "image": s.image_path(),
                "state": if matches!(s.state, SectionState::Published) { "published" } else { "archived" },
            })
        })
        .collect();
    render_view("admin.sections.index", &ctx, json!({ "sections": sections }))
}

pub async fn sections_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouvelle section".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.sections.new", &ctx, json!({ "section": { "state": "published" } }))
}

pub async fn sections_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "section", "title").unwrap_or_default().trim().to_owned();
    let state_raw = extract_str(&input, "section", "state").unwrap_or_else(|| "published".to_string());
    let state = if state_raw == "published" {
        SectionState::Published
    } else {
        SectionState::Archived
    };

    if title.is_empty() || title.chars().count() > Section::MAX_TITLE_LEN {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette section".to_string());
        return render_view(
            "admin.sections.new",
            &ctx,
            json!({ "section": { "title": title, "state": state_raw, "errors": ["Titre invalide"] } }),
        );
    }

    let slug = slugify(&title);
    Section::create()
        .title(title.clone())
        .cached_slug(slug)
        .state(state)
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La section de dépêches {title} /admin/sections a été créée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/sections")
        .with("notice", "Nouvelle section créée.")
        .into_response())
}

pub async fn sections_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(s) = find_section_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier une section".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "admin.sections.edit",
        &ctx,
        json!({
            "section": {
                "id": s.id,
                "title": s.title,
                "slug": s.cached_slug,
                "cached_slug": s.cached_slug,
                "state": if matches!(s.state, SectionState::Published) { "published" } else { "deleted" },
            }
        }),
    )
}

pub async fn sections_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(s) = find_section_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "section", "title").unwrap_or_default().trim().to_owned();
    let state_raw = extract_str(&input, "section", "state").unwrap_or_else(|| "published".to_string());
    let state_db = if state_raw == "published" { "published" } else { "archived" };

    if title.is_empty() || title.chars().count() > Section::MAX_TITLE_LEN {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette section".to_string());
        return render_view(
            "admin.sections.edit",
            &ctx,
            json!({ "section": { "id": s.id, "slug": s.cached_slug, "title": title, "state": state_raw, "errors": ["Titre invalide"] } }),
        );
    }

    let new_slug = if title != s.title {
        let sl = slugify(&title);
        if sl.is_empty() { s.cached_slug.clone() } else { sl }
    } else {
        s.cached_slug.clone()
    };
    let sid = s.id;
    let now = Timestamp::now();
    db::query!("UPDATE sections SET title = {title}, cached_slug = {new_slug}, state = {state_db}, updated_at = {now} WHERE id = {sid}")
        .update()
        .await?;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La section de dépêches {title} /admin/sections a été modifiée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/sections")
        .with("notice", "Section mise à jour.")
        .into_response())
}

pub async fn sections_destroy(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(s) = find_section_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let sid = s.id;
    let now = Timestamp::now();
    db::query!("UPDATE sections SET state = 'archived', updated_at = {now} WHERE id = {sid}")
        .update()
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La section de dépêches {} /admin/sections a été archivée par {uname} /users/{uslug}",
        s.title
    ))
    .await;
    Ok(Redirect::to("/admin/sections")
        .with("notice", "Section archivée")
        .into_response())
}

// ---------------------------------------------------------------------------
// Forums
// ---------------------------------------------------------------------------

pub async fn forums_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les forums".to_string(), "LinuxFr.org".to_string()];
    let raw = Forum::query().order_by(Forum::position.asc()).get().await?;
    let forums: Vec<Value> = raw
        .into_iter()
        .map(|f| {
            json!({
                "id": f.id,
                "title": f.title,
                "slug": f.cached_slug,
                "cached_slug": f.cached_slug,
                "position": f.position,
                "active": matches!(f.state, ForumState::Active),
            })
        })
        .collect();
    render_view("admin.forums.index", &ctx, json!({ "forums": forums }))
}

pub async fn forums_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouveau forum".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.forums.new", &ctx, json!({ "forum": {} }))
}

pub async fn forums_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "forum", "title").unwrap_or_default().trim().to_owned();
    if title.is_empty() || title.chars().count() > Forum::MAX_TITLE_LEN {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce forum".to_string());
        return render_view(
            "admin.forums.new",
            &ctx,
            json!({ "forum": { "title": title, "errors": ["Titre invalide"] } }),
        );
    }

    let max_pos: Option<i32> = db::query!("SELECT COALESCE(MAX(position), 0) FROM forums").scalar().await?;
    let next_pos = max_pos.unwrap_or(0) + 1;
    let slug = slugify(&title);
    Forum::create()
        .title(title.clone())
        .cached_slug(slug)
        .state(ForumState::Active)
        .position(Some(next_pos))
        .await?;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le forum {title} /admin/forums a été créé par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/forums").with("notice", "Forum créé").into_response())
}

pub async fn forums_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(f) = find_forum_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier un forum".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "admin.forums.edit",
        &ctx,
        json!({ "forum": { "id": f.id, "title": f.title, "slug": f.cached_slug, "cached_slug": f.cached_slug } }),
    )
}

pub async fn forums_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(f) = find_forum_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "forum", "title").unwrap_or_default().trim().to_owned();
    if title.is_empty() || title.chars().count() > Forum::MAX_TITLE_LEN {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce forum".to_string());
        return render_view(
            "admin.forums.edit",
            &ctx,
            json!({ "forum": { "id": f.id, "slug": f.cached_slug, "title": title, "errors": ["Titre invalide"] } }),
        );
    }

    let new_slug = if title != f.title {
        let sl = slugify(&title);
        if sl.is_empty() { f.cached_slug.clone() } else { sl }
    } else {
        f.cached_slug.clone()
    };
    let fid = f.id;
    let now = Timestamp::now();
    db::query!("UPDATE forums SET title = {title}, cached_slug = {new_slug}, updated_at = {now} WHERE id = {fid}")
        .update()
        .await?;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le forum {title} /admin/forums a été modifié par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/forums").with("notice", "Forum modifié").into_response())
}

pub async fn forums_archive(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(f) = find_forum_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let fid = f.id;
    let now = Timestamp::now();
    db::query!("UPDATE forums SET state = 'archived', updated_at = {now} WHERE id = {fid}")
        .update()
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le forum {} /admin/forums a été archivé par {uname} /users/{uslug}",
        f.title
    ))
    .await;
    Ok(Redirect::to("/admin/forums").with("notice", "Forum archivé").into_response())
}

pub async fn forums_reopen(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(f) = find_forum_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let fid = f.id;
    let now = Timestamp::now();
    db::query!("UPDATE forums SET state = 'active', updated_at = {now} WHERE id = {fid}")
        .update()
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le forum {} /admin/forums a été réouvert par {uname} /users/{uslug}",
        f.title
    ))
    .await;
    Ok(Redirect::to("/admin/forums").with("notice", "Forum réouvert").into_response())
}

pub async fn forums_destroy(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(f) = find_forum_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    Forum::query().filter(Forum::id.eq(f.id)).delete().await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le forum {} /admin/forums a été supprimé par {uname} /users/{uslug}",
        f.title
    ))
    .await;
    Ok(Redirect::to("/admin/forums").with("notice", "Forum supprimé").into_response())
}

async fn move_forum(raw_id: &str, higher: bool, request: &Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(request).await {
        return Ok(redir.into_response());
    }
    let Some(f) = find_forum_by_param(raw_id).await? else {
        return Ok(error_404());
    };
    let cur_pos = f.position.unwrap_or(0);
    let neighbor = if higher {
        Forum::query()
            .filter(Forum::position.lt(Some(cur_pos)))
            .order_by(Forum::position.desc())
            .first()
            .await?
    } else {
        Forum::query()
            .filter(Forum::position.gt(Some(cur_pos)))
            .order_by(Forum::position.asc())
            .first()
            .await?
    };
    if let Some(other) = neighbor {
        let other_pos = other.position.unwrap_or(cur_pos);
        let fid = f.id;
        let oid = other.id;
        db::query!("UPDATE forums SET position = {other_pos} WHERE id = {fid}").update().await?;
        db::query!("UPDATE forums SET position = {cur_pos} WHERE id = {oid}").update().await?;
    }
    Ok(Redirect::to("/admin/forums").into_response())
}

pub async fn forums_lower(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    move_forum(&raw_id, false, &request).await
}
pub async fn forums_higher(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    move_forum(&raw_id, true, &request).await
}

// ---------------------------------------------------------------------------
// Categories
// ---------------------------------------------------------------------------

pub async fn categories_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les catégories".to_string(), "LinuxFr.org".to_string()];
    let categories = Category::ordered().await?;
    render_view("admin.categories.index", &ctx, json!({ "categories": categories }))
}

pub async fn categories_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouvelle catégorie".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.categories.new", &ctx, json!({ "category": {} }))
}

pub async fn categories_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "category", "title").unwrap_or_default().trim().to_owned();
    if title.is_empty() || title.chars().count() > Category::MAX_TITLE_LEN {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette catégorie".to_string());
        return render_view(
            "admin.categories.new",
            &ctx,
            json!({ "category": { "title": title, "errors": ["Titre invalide"] } }),
        );
    }

    Category::create().title(title.clone()).await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La catégorie {title} du suivi /admin/categories a été créée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/categories")
        .with("notice", "Nouvelle catégorie créée.")
        .into_response())
}

pub async fn categories_edit(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(category) = Category::find(id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier une catégorie".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.categories.edit", &ctx, json!({ "category": category }))
}

pub async fn categories_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(category) = Category::find(id).await? else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "category", "title").unwrap_or_default().trim().to_owned();
    if title.is_empty() || title.chars().count() > Category::MAX_TITLE_LEN {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette catégorie".to_string());
        return render_view(
            "admin.categories.edit",
            &ctx,
            json!({ "category": { "id": category.id, "title": title, "errors": ["Titre invalide"] } }),
        );
    }

    let cid = category.id;
    let now = Timestamp::now();
    db::query!("UPDATE categories SET title = {title}, updated_at = {now} WHERE id = {cid}")
        .update()
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La catégorie {title} du suivi /admin/categories a été modifiée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/categories")
        .with("notice", "Catégorie mise à jour.")
        .into_response())
}

pub async fn categories_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(category) = Category::find(id).await? else {
        return Ok(error_404());
    };
    Category::query().filter(Category::id.eq(category.id)).delete().await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La catégorie {} du suivi /admin/categories a été supprimée par {uname} /users/{uslug}",
        category.title
    ))
    .await;
    Ok(Redirect::to("/admin/categories")
        .with("notice", "Catégorie supprimée")
        .into_response())
}

// ---------------------------------------------------------------------------
// Banners
// ---------------------------------------------------------------------------

pub async fn banners_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Bannière de la page d’accueil".to_string(), "LinuxFr.org".to_string()];
    let banners = Banner::query().order_by(Banner::id.asc()).get().await?;
    render_view("admin.banners.index", &ctx, json!({ "banners": banners }))
}

pub async fn banners_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouvelle bannière".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.banners.new", &ctx, json!({ "banner": {} }))
}

pub async fn banners_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "banner", "title").unwrap_or_default().trim().to_owned();
    let content = extract_str(&input, "banner", "content").unwrap_or_default();
    let active = extract_bool(&input, "banner", "active");
    let preview = is_preview_mode(&input);

    if preview || content.trim().is_empty() {
        let ctx = build_layout_context(&request).await?;
        let mut errs = Vec::new();
        if !preview && content.trim().is_empty() {
            errs.push("Le contenu de la bannière est obligatoire");
        }
        return render_view(
            "admin.banners.new",
            &ctx,
            json!({
                "preview_mode": preview,
                "banner": { "title": title, "content": content, "active": active, "errors": errs }
            }),
        );
    }

    Banner::create()
        .title(Some(title.clone()))
        .content(Some(content))
        .active(Some(active))
        .await?;
    refresh_banners_redis().await;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La bannière {title} /admin/bannieres a été créée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/bannieres")
        .with("notice", "Nouvelle bannière créée.")
        .into_response())
}

pub async fn banners_edit(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(banner) = Banner::find(id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier cette bannière".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.banners.edit", &ctx, json!({ "banner": banner }))
}

pub async fn banners_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(banner) = Banner::find(id).await? else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "banner", "title").unwrap_or_default().trim().to_owned();
    let content = extract_str(&input, "banner", "content").unwrap_or_default();
    let active = extract_bool(&input, "banner", "active");
    let preview = is_preview_mode(&input);

    if preview || content.trim().is_empty() {
        let ctx = build_layout_context(&request).await?;
        let mut errs = Vec::new();
        if !preview && content.trim().is_empty() {
            errs.push("Le contenu de la bannière est obligatoire");
        }
        return render_view(
            "admin.banners.edit",
            &ctx,
            json!({
                "preview_mode": preview,
                "banner": { "id": banner.id, "title": title, "content": content, "active": active, "errors": errs }
            }),
        );
    }

    let bid = banner.id;
    let title_opt = Some(title.clone());
    let content_opt = Some(content);
    let active_opt = Some(active);
    db::query!("UPDATE banners SET title = {title_opt}, content = {content_opt}, active = {active_opt} WHERE id = {bid}")
        .update()
        .await?;
    refresh_banners_redis().await;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La bannière {title} /admin/bannieres a été modifiée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/bannieres")
        .with("notice", "Bannière mise à jour.")
        .into_response())
}

pub async fn banners_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(banner) = Banner::find(id).await? else {
        return Ok(error_404());
    };
    Banner::query().filter(Banner::id.eq(banner.id)).delete().await?;
    refresh_banners_redis().await;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La bannière {} /admin/bannieres a été supprimée par {uname} /users/{uslug}",
        banner.title.as_deref().unwrap_or("")
    ))
    .await;
    Ok(Redirect::to("/admin/bannieres")
        .with("notice", "Bannière supprimée")
        .into_response())
}

// ---------------------------------------------------------------------------
// Logos & Stylesheets
// ---------------------------------------------------------------------------

pub async fn logos_show(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Changer de logo".to_string(), "LinuxFr.org".to_string()];

    let current = redis::get(LogoKeys::REDIS_KEY).await.ok().flatten();
    let mut logos = Vec::new();
    for base in ["../public", "public"] {
        let dir = format!("{base}/{}", LogoKeys::PUBLIC_PATH);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".png") || lower.ends_with(".gif") || lower.ends_with(".jpg") {
                    logos.push(format!("/{}/{name}", LogoKeys::PUBLIC_PATH));
                }
            }
            logos.sort();
            break;
        }
    }

    render_view(
        "admin.logos.show",
        &ctx,
        json!({ "logos": logos, "current": current }),
    )
}

pub async fn logos_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    if let Some(logo) = input.get("logo").and_then(Value::as_str) {
        let _ = redis::set(LogoKeys::REDIS_KEY, logo).await;
    }
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le logo /admin/logo a été modifié par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/logo")
        .with("notice", "Changement de logo enregistré")
        .into_response())
}

pub async fn stylesheets_show(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Feuilles de style".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.stylesheets.show", &ctx, json!({}))
}

pub async fn stylesheets_create(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let input: Value = request.parse().unwrap_or(Value::Null);
    let url = input.get("url").and_then(Value::as_str).unwrap_or("").trim();
    if !url.is_empty() {
        let _ = url;
    }
    Ok(Redirect::to("/admin/stylesheet").into_response())
}

// ---------------------------------------------------------------------------
// Friend sites
// ---------------------------------------------------------------------------

pub async fn friend_sites_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les sites amis".to_string(), "LinuxFr.org".to_string()];
    let friend_sites = FriendSite::ordered().await?;
    render_view(
        "admin.friend_sites.index",
        &ctx,
        json!({ "friend_sites": friend_sites }),
    )
}

pub async fn friend_sites_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouveau site ami".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.friend_sites.new", &ctx, json!({ "friend_site": {} }))
}

pub async fn friend_sites_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "friend_site", "title").unwrap_or_default().trim().to_owned();
    let url = extract_str(&input, "friend_site", "url").unwrap_or_default().trim().to_owned();

    if title.is_empty() || url.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce site".to_string());
        return render_view(
            "admin.friend_sites.new",
            &ctx,
            json!({ "friend_site": { "title": title, "url": url, "errors": ["Nom et adresse obligatoires"] } }),
        );
    }

    let max_pos: Option<i32> = db::query!("SELECT COALESCE(MAX(position), 0) FROM friend_sites").scalar().await?;
    let next_pos = max_pos.unwrap_or(0) + 1;
    FriendSite::create()
        .title(Some(title.clone()))
        .url(Some(url))
        .position(Some(next_pos))
        .await?;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le site ami {title} /admin/sites_amis a été créé par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/sites_amis")
        .with("notice", "Site ami créé")
        .into_response())
}

pub async fn friend_sites_edit(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(site) = FriendSite::find(id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier un site ami".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.friend_sites.edit", &ctx, json!({ "friend_site": site }))
}

pub async fn friend_sites_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(site) = FriendSite::find(id).await? else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "friend_site", "title").unwrap_or_default().trim().to_owned();
    let url = extract_str(&input, "friend_site", "url").unwrap_or_default().trim().to_owned();

    if title.is_empty() || url.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce site".to_string());
        return render_view(
            "admin.friend_sites.edit",
            &ctx,
            json!({ "friend_site": { "id": site.id, "title": title, "url": url, "errors": ["Nom et adresse obligatoires"] } }),
        );
    }

    let sid = site.id;
    let title_opt = Some(title.clone());
    let url_opt = Some(url);
    db::query!("UPDATE friend_sites SET title = {title_opt}, url = {url_opt} WHERE id = {sid}")
        .update()
        .await?;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le site ami {title} /admin/sites_amis a été modifié par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/sites_amis")
        .with("notice", "Site ami modifié")
        .into_response())
}

pub async fn friend_sites_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(site) = FriendSite::find(id).await? else {
        return Ok(error_404());
    };
    FriendSite::query().filter(FriendSite::id.eq(site.id)).delete().await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "Le site ami {} /admin/sites_amis a été supprimé par {uname} /users/{uslug}",
        site.title.as_deref().unwrap_or("")
    ))
    .await;
    Ok(Redirect::to("/admin/sites_amis")
        .with("notice", "Site ami supprimé")
        .into_response())
}

async fn move_friend_site(id: i32, higher: bool, request: &Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(request).await {
        return Ok(redir.into_response());
    }
    let Some(site) = FriendSite::find(id).await? else {
        return Ok(error_404());
    };
    let cur_pos = site.position.unwrap_or(0);
    let neighbor = if higher {
        FriendSite::query()
            .filter(FriendSite::position.lt(Some(cur_pos)))
            .order_by(FriendSite::position.desc())
            .first()
            .await?
    } else {
        FriendSite::query()
            .filter(FriendSite::position.gt(Some(cur_pos)))
            .order_by(FriendSite::position.asc())
            .first()
            .await?
    };
    if let Some(other) = neighbor {
        let other_pos = other.position.unwrap_or(cur_pos);
        let sid = site.id;
        let oid = other.id;
        db::query!("UPDATE friend_sites SET position = {other_pos} WHERE id = {sid}").update().await?;
        db::query!("UPDATE friend_sites SET position = {cur_pos} WHERE id = {oid}").update().await?;
    }
    Ok(Redirect::to("/admin/sites_amis").into_response())
}

pub async fn friend_sites_lower(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    move_friend_site(id, false, &request).await
}
pub async fn friend_sites_higher(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    move_friend_site(id, true, &request).await
}

// ---------------------------------------------------------------------------
// Static Pages
// ---------------------------------------------------------------------------

pub async fn pages_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les pages statiques".to_string(), "LinuxFr.org".to_string()];
    let pages = Page::query().order_by(Page::id.asc()).get().await?;
    render_view("admin.pages.index", &ctx, json!({ "pages": pages }))
}

pub async fn pages_new(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouvelle page".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.pages.new", &ctx, json!({ "page": {} }))
}

pub async fn pages_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "page", "title").unwrap_or_default().trim().to_owned();
    let slug = extract_str(&input, "page", "slug").unwrap_or_default().trim().to_owned();
    let body = extract_str(&input, "page", "body");

    if title.is_empty() || slug.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette page".to_string());
        return render_view(
            "admin.pages.new",
            &ctx,
            json!({ "page": { "title": title, "slug": slug, "body": body, "errors": ["Titre et slug obligatoires"] } }),
        );
    }

    Page::create()
        .title(Some(title.clone()))
        .slug(Some(slug))
        .body(body)
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La page {title} /admin/pages a été créée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/pages")
        .with("notice", "Nouvelle page créée.")
        .into_response())
}

pub async fn pages_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(page) = find_page_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier une page".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.pages.edit", &ctx, json!({ "page": page }))
}

pub async fn pages_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(page) = find_page_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "page", "title").unwrap_or_default().trim().to_owned();
    let slug = extract_str(&input, "page", "slug").unwrap_or_default().trim().to_owned();
    let body = extract_str(&input, "page", "body");

    if title.is_empty() || slug.is_empty() {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette page".to_string());
        return render_view(
            "admin.pages.edit",
            &ctx,
            json!({ "page": { "id": page.id, "title": title, "slug": slug, "body": body, "errors": ["Titre et slug obligatoires"] } }),
        );
    }

    let pid = page.id;
    let title_opt = Some(title.clone());
    let slug_opt = Some(slug);
    let now = Timestamp::now();
    db::query!("UPDATE pages SET title = {title_opt}, slug = {slug_opt}, body = {body}, updated_at = {now} WHERE id = {pid}")
        .update()
        .await?;

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La page {title} /admin/pages a été mise à jour par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/pages")
        .with("notice", "Page mise à jour.")
        .into_response())
}

pub async fn pages_destroy(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(page) = find_page_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    Page::query().filter(Page::id.eq(page.id)).delete().await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "La page {} /admin/pages a été supprimée par {uname} /users/{uslug}",
        page.title.as_deref().unwrap_or("")
    ))
    .await;
    Ok(Redirect::to("/admin/pages")
        .with("notice", "Page supprimée")
        .into_response())
}

// ---------------------------------------------------------------------------
// OAuth Applications
// ---------------------------------------------------------------------------

pub async fn applications_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les applications pour l’API".to_string(), "LinuxFr.org".to_string()];

    let total_count = OauthApplication::query().count().await? as i64;
    let page = page_param(&request);
    let offset = ((page - 1) * APPS_PER_PAGE).max(0) as u64;
    let apps = OauthApplication::query()
        .order_by(OauthApplication::id.desc())
        .limit(APPS_PER_PAGE as u64)
        .offset(offset)
        .get()
        .await?;

    let pagination = PaginationData::build("/admin/applications", page, total_count, APPS_PER_PAGE);
    render_view(
        "admin.applications.index",
        &ctx,
        json!({ "applications": apps, "pagination": pagination }),
    )
}

pub async fn applications_show(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(app) = OauthApplication::find(id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![format!("Application {}", app.name), "LinuxFr.org".to_string()];
    render_view(
        "admin.applications.show",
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
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let Some(app) = OauthApplication::find(id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modifier cette application".to_string(), "LinuxFr.org".to_string()];
    render_view("admin.applications.edit", &ctx, json!({ "application": app }))
}

pub async fn applications_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(app) = OauthApplication::find(id).await? else {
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
        let ctx = build_layout_context(&request).await?;
        return render_view(
            "admin.applications.edit",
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

    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "L’application {name} /admin/applications a été modifiée par {uname} /users/{uslug}"
    ))
    .await;
    Ok(Redirect::to("/admin/applications")
        .with("notice", "Application mise à jour.")
        .into_response())
}

pub async fn applications_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_admin(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(app) = OauthApplication::find(id).await? else {
        return Ok(error_404());
    };
    OauthApplication::query()
        .filter(OauthApplication::id.eq(app.id))
        .delete()
        .await?;
    let (uname, uslug) = actor_display(&auth_acc);
    post_amr_notification(&format!(
        "L’application {} /admin/applications a été supprimée par {uname} /users/{uslug}",
        app.name
    ))
    .await;
    Ok(Redirect::to("/admin/applications")
        .with("notice", "Application supprimée")
        .into_response())
}

// ---------------------------------------------------------------------------
// Blocked Images
// ---------------------------------------------------------------------------

pub async fn images_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_admin(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Images externes bloquées".to_string(), "LinuxFr.org".to_string()];

    let links = redis::lrange(ImageProxy::BLOCKED_KEY, 0, 100)
        .await
        .unwrap_or_default();
    let mut images = Vec::with_capacity(links.len());
    for l in links {
        let blocked = redis::hget(format!("img/{l}"), "status")
            .await
            .ok()
            .flatten()
            .as_deref()
            == Some("Blocked");
        images.push(json!({ "link": l, "blocked": blocked }));
    }

    render_view("admin.images.index", &ctx, json!({ "images": images }))
}
