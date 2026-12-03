use std::collections::BTreeMap;

use laravel::db;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode, header};
use laravel::redis;
use laravel::time::today;
use laravel::view::view;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::models::{
    Account, AccountPreferences, Comment, FriendSite, LogoKeys, Node, Tag, User,
};
use crate::services::auth::{self, AccountAuth, SESSION_ACCOUNT_ID_KEY};

pub const VALID_ORDERS: &[&str] = &[
    "created_at",
    "score",
    "interest",
    "last_commented_at",
    "comments_count",
];

pub const DEFAULT_DESCRIPTION: &str = "L’actualité du logiciel libre et des sujets voisins (DIY, Open Hardware, Open Data, les Communs, etc.), sur un site francophone contributif géré par une équipe bénévole par et pour des libristes enthousiastes";

#[derive(Debug, Clone, Serialize)]
pub struct PaginationPage {
    pub number: i64,
    pub url: String,
    pub current: bool,
    pub is_gap: bool,
    pub rel: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PaginationData {
    pub current_page: i64,
    pub total_pages: i64,
    pub first_url: String,
    pub prev_url: String,
    pub next_url: String,
    pub last_url: String,
    pub pages: Vec<PaginationPage>,
}

impl PaginationData {
    #[must_use]
    pub fn build(base_path: &str, current_page: i64, total_count: i64, per_page: i64) -> Self {
        let per_page = per_page.max(1);
        let total_pages = ((total_count + per_page - 1) / per_page).max(1);
        let current_page = current_page.clamp(1, total_pages);
        let page_url = |p: i64| -> String {
            let sep = if base_path.contains('?') { '&' } else { '?' };
            if p <= 1 {
                base_path.to_string()
            } else {
                format!("{base_path}{sep}page={p}")
            }
        };

        let mut pages = Vec::new();
        let window = 3_i64;
        let mut last_added = 0_i64;
        for p in 1..=total_pages {
            let show = p <= 2
                || p > total_pages - 2
                || (p - current_page).abs() <= window;
            if show {
                if last_added > 0 && p - last_added > 1 {
                    pages.push(PaginationPage {
                        number: 0,
                        url: String::new(),
                        current: false,
                        is_gap: true,
                        rel: None,
                    });
                }
                let rel = if p == current_page - 1 {
                    Some("prev".to_string())
                } else if p == current_page + 1 {
                    Some("next".to_string())
                } else {
                    None
                };
                pages.push(PaginationPage {
                    number: p,
                    url: page_url(p),
                    current: p == current_page,
                    is_gap: false,
                    rel,
                });
                last_added = p;
            }
        }

        Self {
            current_page,
            total_pages,
            first_url: page_url(1),
            prev_url: page_url((current_page - 1).max(1)),
            next_url: page_url((current_page + 1).min(total_pages)),
            last_url: page_url(total_pages),
            pages,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthenticatedAccount {
    pub account: Account,
    pub user: Option<User>,
}

impl AuthenticatedAccount {
    #[must_use]
    pub fn to_account_auth(&self) -> AccountAuth {
        let to_dt = |opt: Option<laravel::time::Timestamp>| {
            opt.and_then(|ts| chrono::DateTime::from_timestamp(ts.as_second(), 0))
        };
        AccountAuth {
            id: self.account.id,
            user_id: self.account.user_id,
            login: self.account.login.clone(),
            email: self.account.email.clone(),
            role: auth::AccountRole::parse(self.account.role.as_str()),
            karma: self.account.karma,
            nb_votes: self.account.nb_votes,
            preferences: self.account.preferences,
            encrypted_password: self.account.encrypted_password.clone(),
            confirmed_at: to_dt(self.account.confirmed_at),
            remember_created_at: to_dt(self.account.remember_created_at),
            reset_password_sent_at: to_dt(self.account.reset_password_sent_at),
            is_blocked: false,
            is_plonked: false,
        }
    }

    #[must_use]
    pub fn to_view_value(&self, has_answers: bool) -> Value {
        let user_val = match &self.user {
            Some(u) => json!({
                "id": u.id,
                "name": u.name,
                "slug": u.cached_slug,
                "cached_slug": u.cached_slug,
                "avatar": u.avatar,
                "custom_avatar_url": u.custom_avatar_url,
                "homesite": u.homesite,
                "signature": u.signature,
                "jabber_id": u.jabber_id,
                "mastodon_url": u.mastodon_url,
            }),
            None => json!({
                "id": self.account.user_id.unwrap_or(0),
                "name": self.account.login,
                "slug": self.account.login,
                "cached_slug": self.account.login,
            }),
        };

        json!({
            "id": self.account.id,
            "user_id": self.account.user_id,
            "login": self.account.login,
            "email": self.account.email,
            "role": self.account.role.as_str(),
            "karma": self.account.karma,
            "nb_votes": self.account.nb_votes,
            "preferences": self.account.preferences,
            "stylesheet": self.account.stylesheet,
            "uploaded_stylesheet": self.account.uploaded_stylesheet,
            "stylesheet_url": self.account.stylesheet,
            "has_answers": has_answers,
            "board_in_sidebar": self.account.has_preference(AccountPreferences::BOARD_IN_SIDEBAR),
            "amr": self.account.is_amr(),
            "admin": self.account.is_admin(),
            "moderator": self.account.is_moderator(),
            "editor": self.account.is_editor(),
            "maintainer": self.account.is_maintainer(),
            "user": user_val,
        })
    }
}

pub async fn current_account(request: &Request) -> laravel::Result<Option<AuthenticatedAccount>> {
    let Ok(session) = request.session() else {
        return Ok(None);
    };
    let Some(account_id) = session.get::<i32>(SESSION_ACCOUNT_ID_KEY) else {
        return Ok(None);
    };
    let Some(account) = Account::find(account_id).await? else {
        return Ok(None);
    };
    if !account.is_active_for_authentication() {
        return Ok(None);
    }

    // Update last_seen_on at most once per day (mirrors ApplicationController#set_account_last_seen)
    let today_date = today();
    if account.last_seen_on != Some(today_date) {
        let aid = account.id;
        let _ = db::query!("UPDATE accounts SET last_seen_on = {today_date} WHERE id = {aid}")
            .update()
            .await;
    }

    let user = if let Some(uid) = account.user_id {
        User::find(uid).await?
    } else {
        None
    };

    Ok(Some(AuthenticatedAccount { account, user }))
}

pub async fn require_account(request: &Request) -> Result<AuthenticatedAccount, Redirect> {
    if let Ok(Some(auth_acc)) = current_account(request).await {
        return Ok(auth_acc);
    }
    if let Ok(session) = request.session() {
        if request.uri().query().is_none() || request.uri().path() != "/compte/connexion" {
            session.put("account_return_to", request.full_url());
        }
        session.flash("alert", "Vous devez vous connecter pour accéder à cette page.");
    }
    Err(Redirect::to("/compte/connexion"))
}

pub async fn require_admin(request: &Request) -> Result<AuthenticatedAccount, Redirect> {
    let acc = require_account(request).await?;
    if acc.account.is_admin() {
        return Ok(acc);
    }
    if let Ok(session) = request.session() {
        session.flash(
            "alert",
            "Vous ne possédez pas les droits nécessaires pour accéder à cette partie du site",
        );
    }
    Err(Redirect::to("/compte/connexion"))
}

pub async fn require_amr(request: &Request) -> Result<AuthenticatedAccount, Redirect> {
    let acc = require_account(request).await?;
    if acc.account.is_amr() {
        return Ok(acc);
    }
    if let Ok(session) = request.session() {
        session.flash(
            "alert",
            "Vous ne possédez pas les droits nécessaires pour accéder à cette partie du site",
        );
    }
    Err(Redirect::to("/compte/connexion"))
}

pub async fn has_unread_answers(user_id: i32) -> bool {
    let rows = db::query!(
        "SELECT 1 AS ok FROM comments WHERE user_id = {user_id} AND answered_to_self = 1 LIMIT 1"
    )
    .select()
    .await
    .unwrap_or_default();
    !rows.is_empty()
}

pub fn valid_order(raw: Option<&str>) -> &'static str {
    match raw {
        Some(o) => VALID_ORDERS
            .iter()
            .copied()
            .find(|&v| v == o)
            .unwrap_or("interest"),
        None => "interest",
    }
}

pub fn page_param(request: &Request) -> i64 {
    request
        .uri()
        .query()
        .and_then(|q| {
            q.split('&').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                if k == "page" {
                    v.parse::<i64>().ok()
                } else {
                    None
                }
            })
        })
        .unwrap_or(1)
        .max(1)
}

pub fn query_param(request: &Request, key: &str) -> Option<String> {
    let q = request.uri().query()?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return percent_encoding::percent_decode_str(v)
                    .decode_utf8()
                    .ok()
                    .map(|s| s.into_owned());
            }
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct LayoutContext {
    pub titles: Vec<String>,
    pub author: Option<String>,
    pub keywords: Vec<String>,
    pub description: String,
    pub feeds: Vec<(String, String)>,
    pub links: Vec<(String, String)>,
    pub dont_index: bool,
    pub body_class: Option<String>,
    pub body_id: Option<String>,
    pub current_account: Option<AuthenticatedAccount>,
    pub has_answers: bool,
    pub current_stylesheet: Option<String>,
    pub logo_image: String,
    pub last_comments: Vec<Value>,
    pub popular_tags: Vec<Value>,
    pub friend_sites: Vec<Value>,
    pub flash: BTreeMap<String, String>,
    pub public_url: String,
}

pub async fn build_layout_context(request: &Request) -> laravel::Result<LayoutContext> {
    let auth_acc = current_account(request).await?;
    let has_answers = if let Some(ref a) = auth_acc {
        if let Some(uid) = a.account.user_id {
            has_unread_answers(uid).await
        } else {
            false
        }
    } else {
        false
    };

    let current_stylesheet = request.cookie("stylesheet");

    let logo_image = match redis::get(LogoKeys::REDIS_KEY).await {
        Ok(Some(url)) if !url.is_empty() => url,
        _ => "/images/logos/default.png".to_string(),
    };

    let footer_comments = Comment::footer().await.unwrap_or_default();
    let mut last_comments: Vec<Value> = Vec::with_capacity(footer_comments.len());
    for fc in footer_comments {
        let node = Node::find(fc.node_id).await.ok().flatten();
        let (ctype, cid) = node
            .as_ref()
            .map(|n| (n.content_type.map(|c| c.name()).unwrap_or(""), n.content_id.unwrap_or(0)))
            .unwrap_or(("", 0));
        let path = content_path_for(ctype, cid, "", None);
        last_comments.push(json!({
            "id": fc.id,
            "title": fc.title,
            "node": {
                "id": fc.node_id,
                "content": {
                    "id": cid,
                    "node_id": fc.node_id,
                    "content_type": ctype,
                    "slug": "",
                    "path": path,
                }
            }
        }));
    }

    let tags = Tag::footer().await.unwrap_or_default();
    let popular_tags: Vec<Value> = tags
        .into_iter()
        .map(|name| {
            json!({
                "name": name,
            })
        })
        .collect();

    let sites = FriendSite::query().order_by(FriendSite::position).get().await.unwrap_or_default();
    let friend_sites: Vec<Value> = sites
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title,
                "url": s.url,
            })
        })
        .collect();

    let mut flash = BTreeMap::new();
    if let Ok(session) = request.session() {
        for key in ["alert", "notice", "status"] {
            if let Some(msg) = session.get::<String>(key) {
                flash.insert(key.to_string(), msg);
            }
        }
    }

    let ua = request.header("user-agent").unwrap_or("");
    let dont_index = query_param(request, "order").is_some()
        || ua.to_ascii_lowercase().contains("appengine-google");

    let scheme = if request.is_secure() { "https" } else { "http" };
    let host = request.host();
    let public_url = if host.is_empty() {
        "https://linuxfr.org".to_string()
    } else {
        format!("{scheme}://{host}")
    };

    Ok(LayoutContext {
        titles: vec!["LinuxFr.org".to_string()],
        author: None,
        keywords: vec![
            "Linux",
            "Logiciel",
            "Libre",
            "GNU",
            "Free",
            "Software",
            "Actualité",
            "Forum",
            "Communauté",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        description: DEFAULT_DESCRIPTION.to_string(),
        feeds: Vec::new(),
        links: Vec::new(),
        dont_index,
        body_class: None,
        body_id: None,
        current_account: auth_acc,
        has_answers,
        current_stylesheet,
        logo_image,
        last_comments,
        popular_tags,
        friend_sites,
        flash,
        public_url,
    })
}

pub fn content_path_for(
    content_type: &str,
    content_id: i32,
    slug: &str,
    parent_slug: Option<&str>,
) -> String {
    let key = if slug.is_empty() {
        content_id.to_string()
    } else {
        slug.to_string()
    };
    match content_type.to_ascii_lowercase().as_str() {
        "news" => format!("/news/{key}"),
        "diary" => {
            let owner = parent_slug.unwrap_or("0");
            format!("/users/{owner}/journaux/{key}")
        }
        "bookmark" => {
            let owner = parent_slug.unwrap_or("0");
            format!("/users/{owner}/liens/{key}")
        }
        "post" => {
            let forum = parent_slug.unwrap_or("0");
            format!("/forums/{forum}/posts/{key}")
        }
        "poll" => format!("/sondages/{key}"),
        "tracker" => format!("/suivi/{key}"),
        "wikipage" | "wiki_page" => format!("/wiki/{key}"),
        _ => format!("/nodes/{content_id}"),
    }
}

pub fn render_view(
    template: &str,
    ctx: &LayoutContext,
    extra: Value,
) -> laravel::Result<Response> {
    let mut map = match extra {
        Value::Object(m) => m,
        _ => Map::new(),
    };

    map.insert("titles".to_string(), json!(ctx.titles));
    if let Some(ref a) = ctx.author {
        map.insert("author".to_string(), json!(a));
    }
    map.insert("keywords".to_string(), json!(ctx.keywords));
    map.insert("description".to_string(), json!(ctx.description));
    map.insert("feeds".to_string(), json!(ctx.feeds));
    map.insert("links".to_string(), json!(ctx.links));
    map.insert("dont_index".to_string(), json!(ctx.dont_index));
    map.insert(
        "body_attr".to_string(),
        json!({
            "class": ctx.body_class,
            "id": ctx.body_id,
        }),
    );
    if let Some(ref acc) = ctx.current_account {
        map.insert(
            "current_account".to_string(),
            acc.to_view_value(ctx.has_answers),
        );
    } else {
        map.insert("current_account".to_string(), Value::Null);
    }
    if let Some(ref ss) = ctx.current_stylesheet {
        map.insert("current_stylesheet".to_string(), json!(ss));
    }
    map.insert("logo_image".to_string(), json!(ctx.logo_image));
    map.insert("last_comments".to_string(), json!(ctx.last_comments));
    map.insert("popular_tags".to_string(), json!(ctx.popular_tags));
    map.insert("friend_sites".to_string(), json!(ctx.friend_sites));
    map.insert("flash".to_string(), json!(ctx.flash));
    map.insert("public_url".to_string(), json!(ctx.public_url));

    let v = view(template, Value::Object(map));
    Ok(v.into_response())
}

pub fn render_format(
    template: &str,
    content_type: &str,
    ctx: &LayoutContext,
    extra: Value,
) -> laravel::Result<Response> {
    let mut resp = render_view(template, ctx, extra)?;
    if let Ok(val) = header::HeaderValue::from_str(content_type) {
        resp.headers_mut().insert(header::CONTENT_TYPE, val);
    }
    Ok(resp)
}

pub fn error_403() -> Response {
    let html = std::fs::read_to_string("../public/errors/403.html")
        .or_else(|_| std::fs::read_to_string("public/errors/403.html"))
        .unwrap_or_else(|_| "<h1>403 Forbidden</h1>".to_string());
    (
        StatusCode::FORBIDDEN,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

pub fn error_404() -> Response {
    let html = std::fs::read_to_string("../public/errors/404.html")
        .or_else(|_| std::fs::read_to_string("public/errors/404.html"))
        .unwrap_or_else(|_| "<h1>404 Not Found</h1>".to_string());
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

pub fn not_enough_karma(ctx: &LayoutContext, content_type: &str) -> laravel::Result<Response> {
    let mut resp = render_view(
        "users.not_enough_karma",
        ctx,
        json!({ "content_type": content_type }),
    )?;
    *resp.status_mut() = StatusCode::FORBIDDEN;
    Ok(resp)
}

pub fn too_old_for_edition(
    ctx: &LayoutContext,
    content_type: &str,
    period_in_minutes: i64,
) -> laravel::Result<Response> {
    let mut resp = render_view(
        "users.too_old_for_edition",
        ctx,
        json!({
            "content_type": content_type,
            "period_in_minutes": period_in_minutes,
        }),
    )?;
    *resp.status_mut() = StatusCode::FORBIDDEN;
    Ok(resp)
}

pub fn slugify(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut prev_dash = false;
    for ch in title.chars() {
        let mapped = match ch {
            'à' | 'â' | 'ä' | 'À' | 'Â' | 'Ä' => Some('a'),
            'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => Some('e'),
            'î' | 'ï' | 'Î' | 'Ï' => Some('i'),
            'ô' | 'ö' | 'Ô' | 'Ö' => Some('o'),
            'ù' | 'û' | 'ü' | 'Ù' | 'Û' | 'Ü' => Some('u'),
            'ç' | 'Ç' => Some('c'),
            'œ' | 'Œ' => Some('o'),
            'æ' | 'Æ' => Some('a'),
            c if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase()),
            _ => None,
        };
        if let Some(c) = mapped {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

pub async fn load_hydrated_nodes(nodes: &[Node]) -> Vec<Value> {
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        let Some(cid) = n.content_id else { continue };
        let ctype = n
            .content_type
            .map(|c| c.name())
            .unwrap_or("");
        let author = if let Some(uid) = n.user_id {
            User::find(uid).await.ok().flatten()
        } else {
            None
        };
        let author_val = author.as_ref().map(|u| {
            json!({
                "id": u.id,
                "name": u.name,
                "slug": u.cached_slug,
                "cached_slug": u.cached_slug,
                "avatar": u.avatar,
                "custom_avatar_url": u.custom_avatar_url,
            })
        });
        let content_val = match ctype {
            "News" => {
                if let Ok(Some(news)) = crate::models::News::find(cid).await {
                    let sec = crate::models::Section::find(news.section_id).await.ok().flatten();
                    json!({
                        "id": news.id,
                        "node_id": n.id,
                        "content_type": "News",
                        "title": news.title,
                        "slug": news.cached_slug,
                        "cached_slug": news.cached_slug,
                        "body": news.body,
                        "second_part": news.second_part,
                        "author_name": news.author_name,
                        "created_at": news.created_at.map(|t| t.to_string()),
                        "section": sec.map(|s| json!({ "id": s.id, "title": s.title, "slug": s.cached_slug })),
                        "path": format!("/news/{}", news.cached_slug),
                    })
                } else {
                    continue;
                }
            }
            "Diary" => {
                if let Ok(Some(d)) = crate::models::Diary::find(cid).await {
                    let owner = if let Some(oid) = d.owner_id {
                        User::find(oid).await.ok().flatten()
                    } else {
                        None
                    };
                    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
                    let path = format!("/users/{owner_slug}/journaux/{}", d.cached_slug);
                    json!({
                        "id": d.id,
                        "node_id": n.id,
                        "content_type": "Diary",
                        "title": d.title,
                        "slug": d.cached_slug,
                        "cached_slug": d.cached_slug,
                        "body": d.truncated_body.as_deref().or(d.body.as_deref()),
                        "created_at": d.created_at.map(|t| t.to_string()),
                        "owner": owner.as_ref().map(|u| json!({ "id": u.id, "name": u.name, "slug": u.cached_slug, "cached_slug": u.cached_slug })),
                        "path": path,
                    })
                } else {
                    continue;
                }
            }
            "Bookmark" => {
                if let Ok(Some(b)) = crate::models::Bookmark::find(cid).await {
                    let owner = if let Some(oid) = b.owner_id {
                        User::find(oid).await.ok().flatten()
                    } else {
                        None
                    };
                    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
                    let path = format!("/users/{owner_slug}/liens/{}", b.cached_slug);
                    json!({
                        "id": b.id,
                        "node_id": n.id,
                        "content_type": "Bookmark",
                        "title": b.title,
                        "slug": b.cached_slug,
                        "cached_slug": b.cached_slug,
                        "link": b.link,
                        "lang": b.lang,
                        "created_at": b.created_at.map(|t| t.to_string()),
                        "owner": owner.as_ref().map(|u| json!({ "id": u.id, "name": u.name, "slug": u.cached_slug, "cached_slug": u.cached_slug })),
                        "path": path,
                    })
                } else {
                    continue;
                }
            }
            "Post" => {
                if let Ok(Some(p)) = crate::models::Post::find(cid).await {
                    let forum = crate::models::Forum::find(p.forum_id).await.ok().flatten();
                    let forum_slug = forum.as_ref().map(|f| f.cached_slug.as_str()).unwrap_or("0");
                    let path = format!("/forums/{forum_slug}/posts/{}", p.cached_slug);
                    json!({
                        "id": p.id,
                        "node_id": n.id,
                        "content_type": "Post",
                        "title": p.title,
                        "slug": p.cached_slug,
                        "cached_slug": p.cached_slug,
                        "body": p.truncated_body.as_deref().or(p.body.as_deref()),
                        "created_at": p.created_at.map(|t| t.to_string()),
                        "forum": forum.as_ref().map(|f| json!({ "id": f.id, "title": f.title, "slug": f.cached_slug, "cached_slug": f.cached_slug })),
                        "path": path,
                    })
                } else {
                    continue;
                }
            }
            "Poll" => {
                if let Ok(Some(poll)) = crate::models::Poll::find(cid).await {
                    let answers = crate::models::PollAnswer::query()
                        .filter(crate::models::PollAnswer::poll_id.eq(poll.id))
                        .order_by(crate::models::PollAnswer::position)
                        .get()
                        .await
                        .unwrap_or_default();
                    json!({
                        "id": poll.id,
                        "node_id": n.id,
                        "content_type": "Poll",
                        "title": poll.title,
                        "slug": poll.cached_slug,
                        "cached_slug": poll.cached_slug,
                        "explanations": poll.explanations,
                        "created_at": poll.created_at.map(|t| t.to_string()),
                        "answers": answers,
                        "path": format!("/sondages/{}", poll.cached_slug),
                    })
                } else {
                    continue;
                }
            }
            "Tracker" => {
                if let Ok(Some(tr)) = crate::models::Tracker::find(cid).await {
                    let cat = crate::models::Category::find(tr.category_id).await.ok().flatten();
                    json!({
                        "id": tr.id,
                        "node_id": n.id,
                        "content_type": "Tracker",
                        "title": tr.title,
                        "slug": tr.cached_slug,
                        "cached_slug": tr.cached_slug,
                        "state": tr.state,
                        "body": tr.truncated_body.as_deref().or(tr.body.as_deref()),
                        "created_at": tr.created_at.map(|t| t.to_string()),
                        "category": cat,
                        "path": format!("/suivi/{}", tr.cached_slug),
                    })
                } else {
                    continue;
                }
            }
            "WikiPage" => {
                if let Ok(Some(w)) = crate::models::WikiPage::find(cid).await {
                    json!({
                        "id": w.id,
                        "node_id": n.id,
                        "content_type": "WikiPage",
                        "title": w.title,
                        "slug": w.cached_slug,
                        "cached_slug": w.cached_slug,
                        "body": w.truncated_body.as_deref().or(w.body.as_deref()),
                        "created_at": w.created_at.map(|t| t.to_string()),
                        "path": format!("/wiki/{}", w.cached_slug),
                    })
                } else {
                    continue;
                }
            }
            _ => continue,
        };

        out.push(json!({
            "id": n.id,
            "content_id": n.content_id,
            "content_type": ctype,
            "user_id": n.user_id,
            "user": author_val,
            "public": n.public,
            "cc_licensed": n.cc_licensed,
            "score": n.score,
            "interest": n.interest,
            "comments_count": n.comments_count,
            "last_commented_at": n.last_commented_at.map(|t| t.to_string()),
            "created_at": n.created_at.map(|t| t.to_string()),
            "updated_at": n.updated_at.map(|t| t.to_string()),
            "content": content_val,
        }));
    }
    out
}
