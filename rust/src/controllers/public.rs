use std::collections::{BTreeMap, HashMap};

use laravel::db;
use laravel::http::{IntoResponse, Json, Method, Redirect, Request, Response, StatusCode, header};
use laravel::prelude::Dates;
use laravel::redis;
use laravel::redis::client::AsyncCommands as _;
use laravel::routing::{Params, Router};
use laravel::time::{Timestamp, ToSpan, civil::Date, tz::TimeZone};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::controllers::common::{
    AuthenticatedAccount, LayoutContext, PaginationData, VALID_ORDERS, build_layout_context, error_403, error_404,
    load_hydrated_nodes, not_enough_karma, page_param, query_param, render_format, render_view, require_account,
    slugify, too_old_for_edition,
};
use crate::models::{
    Account, AccountPreferences, AnonymousStats, ApplicationsStats, Banner, BoardMessage, BoardType, Bookmark,
    Category, CollectiveStats, Comment, CommentState, CommentThread, ContentKind, ContentsStats, Diary, Forum,
    FriendlyIdSlug, LangKeys, Link, ModerationStats, News, NewsState, Node, Page, Poll, PollAnswer, PollState, Post,
    PrizesStats, RedactionStats, Section, Tag, TagList, TagsStats, TopsStats, Tracker, TrackerStats, UriValidator,
    User, UsersStats, WikiPage, WikiVersion,
};
use crate::services::pipeline::{self, PipelineContext};
use crate::services::truncator::lf_truncate;

const PER_PAGE: i64 = 15;

// =============================================================================
// Route registration
// =============================================================================

pub fn register_routes(route: &mut Router) {
    // Static UTF-8 HTML files under public/ (ensures `; charset=utf-8` on legacy HTML without <meta charset>)
    for static_html_path in [
        "/deontologie.html",
        "/association/reglement.html",
        "/association/reglement.old.html",
        "/association/statuts.html",
        "/association/statuts.old.html",
        "/association/statuts.old2009.html",
        "/association/publication-judiciaire.html",
        "/images/logos/index.html",
        "/images/dessins/concours_antidrm/galerie.html",
        "/images/dessins/concours_antidrm/protection_des_livres/licence.html",
        "/errors/400.html",
        "/errors/403.html",
        "/errors/500.html",
    ] {
        route.get(static_html_path, static_public_html);
    }

    // Home
    route.get("/", home_index);

    // Sections
    route.get("/sections", sections_index);
    route.get("/sections/{id}", sections_show);

    // News
    route.get("/news", news_index);
    route.get("/news.atom", news_index_atom);
    route.get("/news/nouveau", news_new);
    route.post("/news", news_create);
    route.get("/news/{id}", news_show);
    route.get("/redirect/{id}", links_show);
    route.get("/{year}/{month}/{day}", news_calendar);

    // Diaries
    route.get("/journaux", diaries_index);
    route.get("/journaux.atom", diaries_index_atom);
    route.get("/journaux/nouveau", diaries_new);
    route.post("/journaux", diaries_create);
    route.get("/users/{user_id}/journaux/{id}", diaries_show);
    route.get("/users/{user_id}/journaux/{id}/modifier", diaries_edit);
    route.on(&[Method::PUT, Method::PATCH], "/users/{user_id}/journaux/{id}", diaries_update);
    route.delete("/users/{user_id}/journaux/{id}", diaries_destroy);
    route.post("/users/{user_id}/journaux/{id}/convert", diaries_convert);
    route.post("/users/{user_id}/journaux/{id}/move", diaries_move);

    // Bookmarks
    route.get("/liens", bookmarks_index);
    route.get("/liens.atom", bookmarks_index_atom);
    route.get("/liens/nouveau", bookmarks_new);
    route.post("/liens", bookmarks_create);
    route.get("/users/{user_id}/liens/{id}", bookmarks_show);
    route.get("/users/{user_id}/liens/{id}/modifier", bookmarks_edit);
    route.on(&[Method::PUT, Method::PATCH], "/users/{user_id}/liens/{id}", bookmarks_update);
    route.delete("/users/{user_id}/liens/{id}", bookmarks_destroy);

    // Users
    route.get("/users/{id}", users_show);
    route.get("/users/{id}/news", users_news);
    route.get("/users/{id}/news.atom", users_news_atom);
    route.get("/users/{id}/journaux", users_journaux);
    route.get("/users/{id}/journaux.atom", users_journaux_atom);
    route.get("/users/{id}/liens", users_liens);
    route.get("/users/{id}/liens.atom", users_liens_atom);
    route.get("/users/{id}/posts", users_posts);
    route.get("/users/{id}/posts.atom", users_posts_atom);
    route.get("/users/{id}/suivi", users_suivi);
    route.get("/users/{id}/comments", users_comments);
    route.get("/users/{id}/comments.atom", users_comments_atom);
    route.get("/users/{id}/wiki", users_wiki);

    // Comments
    route.get("/comments/{id}", comments_templeet);
    route.get("/nodes/{node_id}/comments", comments_index);
    route.get("/nodes/{node_id}/comments.atom", comments_index_atom);
    route.get("/nodes/{node_id}/comments/nouveau", comments_new);
    route.post("/nodes/{node_id}/comments", comments_create);
    route.get("/nodes/{node_id}/comments/{id}", comments_show);
    route.get("/nodes/{node_id}/comments/{id}/answer", comments_answer);
    route.get("/nodes/{node_id}/comments/{id}/modifier", comments_edit);
    route.on(&[Method::PUT, Method::PATCH], "/nodes/{node_id}/comments/{id}", comments_update);
    route.delete("/nodes/{node_id}/comments/{id}", comments_destroy);

    // Votes & Relevances
    route.post("/nodes/{id}/vote/for", votes_for);
    route.post("/nodes/{id}/vote/against", votes_against);
    route.post("/nodes/{node_id}/comments/{id}/relevance/for", relevances_for);
    route.post("/nodes/{node_id}/comments/{id}/relevance/against", relevances_against);

    // Readings
    route.get("/readings", readings_index);
    route.delete("/readings/{id}", readings_destroy);
    route.delete("/readings", readings_destroy_all);

    // Tags
    route.get("/nodes/{node_id}/tags/nouveau", tags_new);
    route.post("/nodes/{node_id}/tags", tags_create);
    route.on(&[Method::PUT, Method::PATCH], "/nodes/{node_id}/tags/{id}", tags_update);
    route.delete("/nodes/{node_id}/tags/{id}", tags_destroy);
    route.get("/tags", tags_index);
    route.get("/tags/autocomplete", tags_autocomplete);
    route.get("/tags/{id}", tags_show);
    route.get("/tags/{id}/public", tags_public);
    route.get("/tags/{id}/public.atom", tags_public_atom);
    route.post("/tags/{id}/hide", tags_hide);

    // Search
    route.get("/recherche", search_index);
    route.get("/recherche/{type}", search_index);
    route.get("/recherche/{type}/{facet}", search_index);

    // Statistics
    route.get("/statistiques/tracker", stats_tracker);
    route.get("/statistiques/prizes", stats_prizes);
    route.get("/statistiques/users", stats_users);
    route.get("/statistiques/top", stats_top);
    route.get("/statistiques/moderation", stats_moderation);
    route.get("/statistiques/redaction", stats_redaction);
    route.get("/statistiques/contents", stats_contents);
    route.get("/statistiques/comments", stats_comments);
    route.get("/statistiques/tags", stats_tags);
    route.get("/statistiques/applications", stats_applications);
    route.get("/statistiques/anonymous", stats_anonymous);
    route.get("/statistiques/collective", stats_collective);

    // Static fixed routes
    route.get("/proposer-un-contenu", static_submit_content);
    route.get("/changelog", static_changelog);
}

/// Registers the `/{id}` CMS page catch-all fallback so `ServeDir` (`public/`)
/// serves static files (`/favicon.png`, `/robots.txt`, etc.) before CMS lookup.
pub fn register_static_fallback(route: &mut Router) {
    route.fallback(static_fallback);
}

// =============================================================================
// Shared helpers
// =============================================================================

pub(crate) fn strip_format<'a>(raw: &'a str, allowed: &[&'static str]) -> (&'a str, Option<&'static str>) {
    for &ext in allowed {
        let suffix = format!(".{ext}");
        if let Some(stem) = raw.strip_suffix(&suffix) {
            return (stem, Some(ext));
        }
    }
    (raw, None)
}

pub(crate) fn request_wants_atom(request: &Request, ext: Option<&str>) -> bool {
    ext == Some("atom")
        || query_param(request, "format").as_deref() == Some("atom")
        || request.prefers(&["text/html", "application/atom+xml"]) == Some("application/atom+xml")
}

pub(crate) fn request_wants_md(request: &Request, ext: Option<&str>) -> bool {
    ext == Some("md")
        || query_param(request, "format").as_deref() == Some("md")
        || request.prefers(&["text/html", "text/markdown"]) == Some("text/markdown")
}

pub(crate) fn wants_json(request: &Request) -> bool {
    request.expects_json()
        || query_param(request, "format").as_deref() == Some("json")
}

fn scrub_json_nulls(val: &mut Value) {
    match val {
        Value::Null => *val = Value::String(String::new()),
        Value::Array(arr) => {
            for item in arr {
                scrub_json_nulls(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                scrub_json_nulls(v);
            }
        }
        _ => {}
    }
}

pub(crate) fn parse_form_input<T: serde::de::DeserializeOwned + Default>(request: &Request) -> T {
    let mut val: Value = request.parse().unwrap_or(Value::Null);
    scrub_json_nulls(&mut val);
    serde_json::from_value(val).unwrap_or_default()
}

pub(crate) fn redirect_back(request: &Request, fallback: &str) -> Redirect {
    let target = request
        .header("referer")
        .filter(|r| !r.is_empty())
        .unwrap_or(fallback);
    Redirect::to(target)
}

pub(crate) fn user_to_json(u: &User, public_url: &str) -> Value {
    json!({
        "id": u.id,
        "name": u.display_name(),
        "slug": u.cached_slug,
        "cached_slug": u.cached_slug,
        "homesite": u.homesite,
        "jabber_id": u.jabber_id,
        "mastodon_url": u.mastodon_url,
        "signature": u.signature,
        "avatar": u.avatar,
        "custom_avatar_url": u.custom_avatar_url,
        "avatar_url": u.avatar_url(public_url),
        "created_at": u.created_at.map(|t| t.to_string()),
    })
}

pub(crate) fn format_poll_answer(answer: &str) -> String {
    let escaped = answer
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let re = Regex::new(r"\[([^\]]*)\]\(([^)]*)\)").expect("valid link regex");
    re.replace_all(&escaped, |caps: &regex::Captures<'_>| {
        let label = &caps[1];
        let url = &caps[2];
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ftp://")
            || lower.starts_with("git://")
        {
            format!(r#"<a href="{url}">{label}</a>"#)
        } else {
            "❌protocol".to_string()
        }
    })
    .into_owned()
}

async fn load_langs_list() -> Vec<(String, String)> {
    let Ok(mut conn) = redis::default_connection() else {
        return vec![("Français".to_string(), "fr".to_string()), ("Anglais".to_string(), "en".to_string())];
    };
    let keys: Vec<String> = conn.lrange(LangKeys::LIST_KEY, 0, -1).await.unwrap_or_default();
    if keys.is_empty() {
        return vec![("Français".to_string(), "fr".to_string()), ("Anglais".to_string(), "en".to_string())];
    }
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let label: Option<String> = conn.get(LangKeys::item_key(&k)).await.ok().flatten();
        out.push((label.unwrap_or_else(|| k.clone()), k));
    }
    out
}

async fn valid_lang_codes() -> Vec<String> {
    let Ok(mut conn) = redis::default_connection() else {
        return vec!["fr".to_string(), "en".to_string()];
    };
    let keys: Vec<String> = conn.lrange(LangKeys::LIST_KEY, 0, -1).await.unwrap_or_default();
    if keys.is_empty() {
        return vec!["fr".to_string(), "en".to_string()];
    }
    keys.into_iter().filter(|k| k != LangKeys::UNKNOWN_CODE).collect()
}

pub(crate) async fn push_amr_board_notification(message: &str) {
    let Ok(mut conn) = redis::default_connection() else {
        return;
    };
    let Ok(id): Result<i64, _> = conn.incr(BoardMessage::ID_COUNTER_KEY, 1i64).await else {
        return;
    };
    let now = Timestamp::now().as_second().to_string();
    let msg_key = BoardMessage::msg_key(id);
    let _: Result<(), _> = conn
        .hset_multiple(
            &msg_key,
            &[
                ("msg", format!("<b>{message}</b>").as_str()),
                ("ua", ""),
                ("user", "Notification"),
                ("url", ""),
                ("date", &now),
            ],
        )
        .await;
    let chan = BoardMessage::chan_key(BoardType::Amr, None);
    let _: Result<usize, _> = conn.lpush(&chan, id.to_string()).await;
    let extra: Vec<String> = conn
        .lrange(&chan, BoardMessage::NB_MSG_PER_CHAN as isize, -1)
        .await
        .unwrap_or_default();
    for old_id in extra {
        if let Ok(oid) = old_id.parse::<i64>() {
            let _: Result<usize, _> = conn.del(BoardMessage::msg_key(oid)).await;
        }
    }
    let _: Result<(), _> = conn.ltrim(&chan, 0, (BoardMessage::NB_MSG_PER_CHAN - 1) as isize).await;
}

async fn node_read_status_for(node: &Node, viewer: Option<&AuthenticatedAccount>) -> (Value, i64) {
    let Some(acc) = viewer else {
        return (json!("read"), 0);
    };
    let key = Node::reading_redis_key(node.id, acc.account.id);
    let last_read_ts: Option<i64> = redis::get(&key)
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i64>().ok());
    let Some(r_ts) = last_read_ts else {
        return (json!("not_read"), 0);
    };
    let Some(last_commented) = node.last_commented_at else {
        return (json!("no_comments"), 0);
    };
    if r_ts >= last_commented.as_second() {
        return (json!("read"), 0);
    }
    let cutoff = Timestamp::from_second(r_ts).unwrap_or(last_commented);
    let nid = node.id;
    let unread: i64 = db::query!(
        "SELECT COUNT(*) FROM comments WHERE node_id = {nid} AND created_at > {cutoff}"
    )
    .scalar()
    .await
    .ok()
    .flatten()
    .unwrap_or(0);
    if unread > 0 {
        (json!(unread), unread)
    } else {
        (json!("read"), 0)
    }
}

pub(crate) async fn mark_node_read(node_id: i32, account_id: i32) {
    let key = Node::reading_redis_key(node_id, account_id);
    let now = Timestamp::now().as_second().to_string();
    if let Ok(mut conn) = redis::default_connection() {
        let _: Result<(), _> = conn.set_ex(&key, now, Node::READING_TTL_SECONDS).await;
        let dash_key = format!("dashboard/{account_id}");
        let _: Result<usize, _> = conn.srem(&dash_key, node_id.to_string()).await;
    }
}

pub(crate) async fn build_render_item(
    node: &Node,
    viewer: Option<&AuthenticatedAccount>,
    public_url: &str,
    full_body: bool,
) -> Option<Value> {
    let cid = node.content_id?;
    let ctype = node.content_type.as_ref().map(|c| c.name()).unwrap_or("");
    let author = if let Some(uid) = node.user_id {
        User::find(uid).await.ok().flatten()
    } else {
        None
    };
    let author_json = author.as_ref().map(|u| user_to_json(u, public_url));
    let tags = node.popular_tags(7).await.unwrap_or_default();
    let mut tags_json = Vec::with_capacity(tags.len());
    let nid = node.id;
    for t in &tags {
        let tagged_by_current = if let Some(acc) = viewer {
            if let Some(uid) = acc.account.user_id {
                let tname = &t.name;
                let cnt: i64 = db::query!(
                    "SELECT COUNT(*) FROM taggings INNER JOIN tags ON tags.id = taggings.tag_id \
                     WHERE taggings.node_id = {nid} AND taggings.user_id = {uid} AND tags.name = {tname}"
                )
                .scalar()
                .await
                .ok()
                .flatten()
                .unwrap_or(0);
                cnt > 0
            } else {
                false
            }
        } else {
            false
        };
        tags_json.push(json!({
            "name": t.name,
            "slug": t.name,
            "cnt": t.cnt,
            "tagged_by_current": tagged_by_current,
        }));
    }

    let (read_status, unread_count) = node_read_status_for(node, viewer).await;
    let ppp_id: Option<i32> = redis::get(Node::PPP_REDIS_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse().ok());
    let on_ppp = ppp_id == Some(node.id);

    let already_voted = if let Some(acc) = viewer {
        redis::exists(Node::vote_redis_key(node.id, acc.account.id))
            .await
            .unwrap_or(false)
    } else {
        false
    };
    let can_vote = viewer.is_some_and(|acc| node.is_votable_by(&acc.account, already_voted));

    let node_base = json!({
        "id": node.id,
        "content_id": node.content_id,
        "content_type": ctype,
        "user_id": node.user_id,
        "user": author_json,
        "public": node.public,
        "cc_licensed": node.cc_licensed,
        "score": node.score,
        "interest": node.interest,
        "comments_count": node.comments_count,
        "last_commented_at": node.last_commented_at.map(|t| t.to_string()),
        "created_at": node.created_at.map(|t| t.to_string()),
        "updated_at": node.updated_at.map(|t| t.to_string()),
        "popular_tags": tags_json,
        "tags": tags_json,
        "read_status": read_status,
        "unread_comments_count": unread_count,
        "on_ppp": on_ppp,
        "can_vote": can_vote,
        "can_tag": viewer.is_some() && node.public,
    });

    let now = Timestamp::now();
    let too_old = node.is_too_old_for_comments(now);

    match ctype {
        "News" => {
            let news = News::find(cid).await.ok().flatten()?;
            let sec = Section::find(news.section_id).await.ok().flatten();
            let links = Link::query()
                .filter(Link::news_id.eq(news.id))
                .get()
                .await
                .unwrap_or_default();
            let links_json: Vec<Value> = links
                .iter()
                .map(|l| json!({ "id": l.id, "title": l.title, "url": l.url, "lang": l.lang }))
                .collect();
            let attendees = news.attendees().await.unwrap_or_default();
            let edited_by: Vec<Value> = attendees
                .into_iter()
                .filter(|a| Some(a.id) != node.user_id && a.id != User::ANONYMOUS_USER_ID)
                .map(|a| json!({ "id": a.id, "name": a.name.unwrap_or_else(|| a.cached_slug.clone()), "slug": a.cached_slug, "cached_slug": a.cached_slug }))
                .collect();
            let moderator = if let Some(mid) = news.moderator_id {
                User::find(mid).await.ok().flatten().map(|u| user_to_json(&u, public_url))
            } else {
                None
            };
            let can_update = viewer.is_some_and(|acc| news.updatable_by(&acc.account));
            let path = format!("/news/{}", news.cached_slug);
            let mut nobj = node_base.clone();
            if let Some(m) = nobj.as_object_mut() {
                m.insert("content".into(), json!({
                    "id": news.id,
                    "content_type": "News",
                    "title": news.title,
                    "slug": news.cached_slug,
                    "cached_slug": news.cached_slug,
                    "path": path,
                    "too_old_for_comments": too_old,
                }));
            }
            Some(json!({
                "id": news.id,
                "node_id": node.id,
                "content_type": "News",
                "title": news.title,
                "slug": news.cached_slug,
                "cached_slug": news.cached_slug,
                "body": news.body,
                "second_part": if full_body { news.second_part.clone() } else { None },
                "author_name": news.author_name,
                "published": news.is_published(),
                "created_at": news.created_at.map(|t| t.to_string()),
                "updated_at": news.updated_at.map(|t| t.to_string()),
                "section": sec.map(|s| json!({ "id": s.id, "title": s.title, "slug": s.cached_slug, "cached_slug": s.cached_slug, "image": s.image_path() })),
                "links": links_json,
                "edited_by": edited_by,
                "moderator": moderator,
                "user": author_json,
                "score": node.score,
                "alternative_formats": true,
                "can_update": can_update,
                "path": path,
                "node": nobj,
            }))
        }
        "Diary" => {
            let d = Diary::find(cid).await.ok().flatten()?;
            let owner = if let Some(oid) = d.owner_id {
                User::find(oid).await.ok().flatten()
            } else {
                None
            };
            let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
            let path = format!("/users/{owner_slug}/journaux/{}", d.cached_slug);
            let converted_news = if let Some(nid) = d.converted_news_id {
                News::find(nid).await.ok().flatten().map(|n| json!({
                    "id": n.id,
                    "title": n.title,
                    "slug": n.cached_slug,
                    "cached_slug": n.cached_slug,
                    "content_type": "News",
                    "path": format!("/news/{}", n.cached_slug),
                }))
            } else {
                None
            };
            let can_update = viewer.is_some_and(|acc| d.updatable_by(&acc.account));
            let mut nobj = node_base.clone();
            if let Some(m) = nobj.as_object_mut() {
                m.insert("content".into(), json!({
                    "id": d.id,
                    "content_type": "Diary",
                    "title": d.title,
                    "slug": d.cached_slug,
                    "cached_slug": d.cached_slug,
                    "path": path,
                    "too_old_for_comments": too_old,
                }));
            }
            Some(json!({
                "id": d.id,
                "node_id": node.id,
                "content_type": "Diary",
                "title": d.title,
                "slug": d.cached_slug,
                "cached_slug": d.cached_slug,
                "body": d.body,
                "truncated_body": d.truncated_body,
                "wiki_body": d.wiki_body,
                "created_at": d.created_at.map(|t| t.to_string()),
                "updated_at": d.updated_at.map(|t| t.to_string()),
                "owner": owner.as_ref().map(|u| user_to_json(u, public_url)),
                "converted_news": converted_news,
                "user": author_json,
                "score": node.score,
                "alternative_formats": true,
                "can_update": can_update,
                "path": path,
                "node": nobj,
            }))
        }
        "Bookmark" => {
            let b = Bookmark::find(cid).await.ok().flatten()?;
            let owner = if let Some(oid) = b.owner_id {
                User::find(oid).await.ok().flatten()
            } else {
                None
            };
            let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
            let path = format!("/users/{owner_slug}/liens/{}", b.cached_slug);
            let can_update = viewer.is_some_and(|acc| b.updatable_by(&acc.account));
            let mut nobj = node_base.clone();
            if let Some(m) = nobj.as_object_mut() {
                m.insert("content".into(), json!({
                    "id": b.id,
                    "content_type": "Bookmark",
                    "title": b.title,
                    "slug": b.cached_slug,
                    "cached_slug": b.cached_slug,
                    "path": path,
                    "too_old_for_comments": too_old,
                }));
            }
            Some(json!({
                "id": b.id,
                "node_id": node.id,
                "content_type": "Bookmark",
                "title": b.title,
                "slug": b.cached_slug,
                "cached_slug": b.cached_slug,
                "link": b.link,
                "lang": b.lang,
                "created_at": b.created_at.map(|t| t.to_string()),
                "updated_at": b.updated_at.map(|t| t.to_string()),
                "owner": owner.as_ref().map(|u| user_to_json(u, public_url)),
                "user": author_json,
                "score": node.score,
                "label_for_expand": Bookmark::LABEL_FOR_EXPAND,
                "alternative_formats": false,
                "can_update": can_update,
                "path": path,
                "node": nobj,
            }))
        }
        "Post" => {
            let p = Post::find(cid).await.ok().flatten()?;
            let forum = Forum::find(p.forum_id).await.ok().flatten()?;
            let path = format!("/forums/{}/posts/{}", forum.cached_slug, p.cached_slug);
            let can_update = viewer.is_some_and(|acc| p.updatable_by(&acc.account, node.user_id));
            let mut nobj = node_base.clone();
            if let Some(m) = nobj.as_object_mut() {
                m.insert("content".into(), json!({
                    "id": p.id,
                    "content_type": "Post",
                    "title": p.title,
                    "slug": p.cached_slug,
                    "cached_slug": p.cached_slug,
                    "path": path,
                    "too_old_for_comments": too_old,
                }));
            }
            Some(json!({
                "id": p.id,
                "node_id": node.id,
                "content_type": "Post",
                "title": p.title,
                "slug": p.cached_slug,
                "cached_slug": p.cached_slug,
                "body": p.body,
                "truncated_body": p.truncated_body,
                "created_at": p.created_at.map(|t| t.to_string()),
                "updated_at": p.updated_at.map(|t| t.to_string()),
                "forum": json!({ "id": forum.id, "title": forum.title, "slug": forum.cached_slug, "cached_slug": forum.cached_slug }),
                "user": author_json,
                "score": node.score,
                "alternative_formats": true,
                "can_update": can_update,
                "path": path,
                "node": nobj,
            }))
        }
        "Poll" => {
            let poll = Poll::find(cid).await.ok().flatten()?;
            let answers = PollAnswer::query()
                .filter(PollAnswer::poll_id.eq(poll.id))
                .order_by(PollAnswer::position.asc())
                .get()
                .await
                .unwrap_or_default();
            let total_votes: i64 = answers.iter().map(|a| i64::from(a.votes)).sum();
            let answers_json: Vec<Value> = answers
                .iter()
                .map(|a| json!({
                    "id": a.id,
                    "answer": a.answer,
                    "formatted": format_poll_answer(&a.answer),
                    "votes": a.votes,
                    "position": a.position,
                    "percent": a.percent_formatted(total_votes),
                }))
                .collect();
            let path = format!("/sondages/{}", poll.cached_slug);
            let mut nobj = node_base.clone();
            if let Some(m) = nobj.as_object_mut() {
                m.insert("content".into(), json!({
                    "id": poll.id,
                    "content_type": "Poll",
                    "title": poll.title,
                    "slug": poll.cached_slug,
                    "cached_slug": poll.cached_slug,
                    "path": path,
                    "too_old_for_comments": too_old,
                }));
            }
            Some(json!({
                "id": poll.id,
                "node_id": node.id,
                "content_type": "Poll",
                "title": poll.title,
                "slug": poll.cached_slug,
                "cached_slug": poll.cached_slug,
                "explanations": poll.explanations,
                "answers": answers_json,
                "total_votes": total_votes,
                "published": matches!(poll.state, PollState::Published),
                "answerable": matches!(poll.state, PollState::Published),
                "created_at": poll.created_at.map(|t| t.to_string()),
                "updated_at": poll.updated_at.map(|t| t.to_string()),
                "user": author_json,
                "score": node.score,
                "alternative_formats": true,
                "can_update": viewer.is_some_and(|acc| acc.account.is_amr()),
                "path": path,
                "node": nobj,
            }))
        }
        "Tracker" => {
            let tr = Tracker::find(cid).await.ok().flatten()?;
            let cat = Category::find(tr.category_id).await.ok().flatten();
            let assigned = if let Some(aid) = tr.assigned_to_user_id {
                User::find(aid).await.ok().flatten()
            } else {
                None
            };
            let path = format!("/suivi/{}", tr.cached_slug);
            let can_update = viewer.is_some_and(|acc| tr.updatable_by(&acc.account, node.user_id));
            let mut nobj = node_base.clone();
            if let Some(m) = nobj.as_object_mut() {
                m.insert("content".into(), json!({
                    "id": tr.id,
                    "content_type": "Tracker",
                    "title": tr.title,
                    "slug": tr.cached_slug,
                    "cached_slug": tr.cached_slug,
                    "path": path,
                    "too_old_for_comments": false,
                }));
            }
            Some(json!({
                "id": tr.id,
                "node_id": node.id,
                "content_type": "Tracker",
                "title": tr.title,
                "slug": tr.cached_slug,
                "cached_slug": tr.cached_slug,
                "state": tr.state,
                "state_name": tr.state.state_name(),
                "category_id": tr.category_id,
                "category_title": cat.as_ref().map(|c| c.title.as_str()).unwrap_or(""),
                "category": cat,
                "assigned_to_user_id": tr.assigned_to_user_id,
                "assigned_to": assigned.as_ref().map(|u| u.display_name()).unwrap_or("personne"),
                "body": tr.body,
                "truncated_body": tr.truncated_body,
                "created_at": tr.created_at.map(|t| t.to_string()),
                "updated_at": tr.updated_at.map(|t| t.to_string()),
                "user": author_json,
                "score": node.score,
                "alternative_formats": true,
                "can_update": can_update,
                "path": path,
                "node": nobj,
            }))
        }
        "WikiPage" => {
            let w = WikiPage::find(cid).await.ok().flatten()?;
            let path = format!("/wiki/{}", w.cached_slug);
            let can_update = viewer.is_some_and(|acc| WikiPage::editable_by(&acc.account));
            let mut nobj = node_base.clone();
            if let Some(m) = nobj.as_object_mut() {
                m.insert("content".into(), json!({
                    "id": w.id,
                    "content_type": "WikiPage",
                    "title": w.title,
                    "slug": w.cached_slug,
                    "cached_slug": w.cached_slug,
                    "path": path,
                    "too_old_for_comments": false,
                }));
            }
            Some(json!({
                "id": w.id,
                "node_id": node.id,
                "content_type": "WikiPage",
                "title": w.title,
                "slug": w.cached_slug,
                "cached_slug": w.cached_slug,
                "body": w.body,
                "truncated_body": w.truncated_body,
                "created_at": w.created_at.map(|t| t.to_string()),
                "updated_at": w.updated_at.map(|t| t.to_string()),
                "user": author_json,
                "score": node.score,
                "alternative_formats": true,
                "can_update": can_update,
                "path": path,
                "node": nobj,
            }))
        }
        _ => None,
    }
}

pub(crate) async fn hydrate_nodes_for_view(
    nodes: &[Node],
    viewer: Option<&AuthenticatedAccount>,
    public_url: &str,
) -> Vec<Value> {
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        if let Some(v) = build_render_item(n, viewer, public_url, false).await {
            out.push(v);
        }
    }
    out
}

pub(crate) async fn query_public_nodes(
    kinds: &[&str],
    order: &str,
    user_id: Option<i32>,
    limit: u64,
    offset: u64,
) -> laravel::Result<(Vec<Node>, i64)> {
    if kinds.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let kind_vec: Vec<String> = kinds.iter().map(|s| (*s).to_owned()).collect();
    let total: i64 = match user_id {
        Some(uid) => {
            db::query!(
                "SELECT COUNT(*) FROM nodes WHERE public = 1 AND user_id = {uid} AND content_type IN ({...kind_vec})"
            )
            .scalar()
            .await?
            .unwrap_or(0)
        }
        None => {
            db::query!(
                "SELECT COUNT(*) FROM nodes WHERE public = 1 AND content_type IN ({...kind_vec})"
            )
            .scalar()
            .await?
            .unwrap_or(0)
        }
    };

    let nodes = match (user_id, order) {
        (Some(uid), "created_at") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND user_id = {uid} AND content_type IN ({...kind_vec}) \
                 ORDER BY created_at DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (Some(uid), "score") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND user_id = {uid} AND content_type IN ({...kind_vec}) \
                 ORDER BY score DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (Some(uid), "last_commented_at") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND user_id = {uid} AND content_type IN ({...kind_vec}) \
                 ORDER BY last_commented_at DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (Some(uid), "comments_count") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND user_id = {uid} AND content_type IN ({...kind_vec}) \
                 ORDER BY comments_count DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (Some(uid), _) => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND user_id = {uid} AND content_type IN ({...kind_vec}) \
                 ORDER BY interest DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (None, "created_at") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND content_type IN ({...kind_vec}) \
                 ORDER BY created_at DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (None, "score") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND content_type IN ({...kind_vec}) \
                 ORDER BY score DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (None, "last_commented_at") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND content_type IN ({...kind_vec}) \
                 ORDER BY last_commented_at DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (None, "comments_count") => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND content_type IN ({...kind_vec}) \
                 ORDER BY comments_count DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
        (None, _) => {
            db::query!(
                "SELECT * FROM nodes WHERE public = 1 AND content_type IN ({...kind_vec}) \
                 ORDER BY interest DESC LIMIT {limit} OFFSET {offset}"
            )
            .select_as::<Node>()
            .await?
        }
    };
    Ok((nodes, total))
}

pub(crate) async fn resolve_friendly_id(sluggable_type: &str, slug_or_id: &str) -> laravel::Result<Option<i32>> {
    if let Ok(id) = slug_or_id.parse::<i32>() {
        return Ok(Some(id));
    }
    let row: Option<FriendlyIdSlug> = db::query!(
        "SELECT * FROM friendly_id_slugs WHERE sluggable_type = {sluggable_type} AND slug = {slug_or_id} ORDER BY id DESC LIMIT 1"
    )
    .select_one_as::<FriendlyIdSlug>()
    .await?;
    Ok(row.and_then(|r| r.sluggable_id))
}

async fn find_section_by_param(raw: &str) -> laravel::Result<Option<Section>> {
    if let Some(s) = Section::query().filter(Section::cached_slug.eq(raw)).first().await? {
        return Ok(Some(s));
    }
    if let Some(id) = resolve_friendly_id("Section", raw).await? {
        return Section::find(id).await;
    }
    Ok(None)
}

async fn find_news_by_param(raw: &str) -> laravel::Result<Option<News>> {
    if let Some(n) = News::query().filter(News::cached_slug.eq(raw)).first().await? {
        return Ok(Some(n));
    }
    if let Some(id) = resolve_friendly_id("News", raw).await? {
        return News::find(id).await;
    }
    Ok(None)
}

async fn find_user_by_param(raw: &str) -> laravel::Result<Option<User>> {
    if let Some(u) = User::query().filter(User::cached_slug.eq(raw)).first().await? {
        return Ok(Some(u));
    }
    if let Some(id) = resolve_friendly_id("User", raw).await? {
        return User::find(id).await;
    }
    Ok(None)
}

async fn find_diary_by_param(user_id: Option<i32>, raw: &str) -> laravel::Result<Option<Diary>> {
    if let Some(uid) = user_id {
        if let Some(d) = Diary::query()
            .filter(Diary::owner_id.eq(Some(uid)) & Diary::cached_slug.eq(raw))
            .first()
            .await?
        {
            return Ok(Some(d));
        }
    }
    if let Some(d) = Diary::query().filter(Diary::cached_slug.eq(raw)).first().await? {
        return Ok(Some(d));
    }
    if let Some(id) = resolve_friendly_id("Diary", raw).await? {
        return Diary::find(id).await;
    }
    Ok(None)
}

async fn find_bookmark_by_param(user_id: Option<i32>, raw: &str) -> laravel::Result<Option<Bookmark>> {
    if let Some(uid) = user_id {
        if let Some(b) = Bookmark::query()
            .filter(Bookmark::owner_id.eq(Some(uid)) & Bookmark::cached_slug.eq(raw))
            .first()
            .await?
        {
            return Ok(Some(b));
        }
    }
    if let Some(b) = Bookmark::query().filter(Bookmark::cached_slug.eq(raw)).first().await? {
        return Ok(Some(b));
    }
    if let Some(id) = resolve_friendly_id("Bookmark", raw).await? {
        return Bookmark::find(id).await;
    }
    Ok(None)
}

pub(crate) async fn find_node_for_content(content_type: &str, content_id: i32) -> laravel::Result<Option<Node>> {
    db::query!(
        "SELECT * FROM nodes WHERE content_type = {content_type} AND content_id = {content_id} LIMIT 1"
    )
    .select_one_as::<Node>()
    .await
}

pub(crate) async fn load_comment_threads_json(
    node_id: i32,
    node_content_json: &Value,
    viewer: Option<&AuthenticatedAccount>,
    public_url: &str,
) -> laravel::Result<Vec<Value>> {
    let comments = Comment::query()
        .filter(Comment::node_id.eq(node_id) & !Comment::materialized_path.is_null())
        .order_by(Comment::materialized_path.asc())
        .get()
        .await?;

    let last_read_ts: Option<i64> = if let Some(acc) = viewer {
        redis::get(Node::reading_redis_key(node_id, acc.account.id))
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
    } else {
        None
    };

    let threads = CommentThread::build_tree(comments);
    let mut out = Vec::with_capacity(threads.len());
    for th in threads {
        out.push(serialize_thread(&th, node_content_json, viewer, last_read_ts, public_url).await);
    }
    Ok(out)
}

fn serialize_thread<'a>(
    thread: &'a CommentThread,
    node_content_json: &'a Value,
    viewer: Option<&'a AuthenticatedAccount>,
    last_read_ts: Option<i64>,
    public_url: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send + 'a>> {
    Box::pin(async move {
        let c_json = comment_to_json(&thread.comment, node_content_json, viewer, last_read_ts, !thread.children.is_empty(), public_url).await;
        let mut children = Vec::with_capacity(thread.children.len());
        for ch in &thread.children {
            children.push(serialize_thread(ch, node_content_json, viewer, last_read_ts, public_url).await);
        }
        json!({
            "comment": c_json,
            "children": children,
        })
    })
}

async fn comment_to_json(
    c: &Comment,
    node_content_json: &Value,
    viewer: Option<&AuthenticatedAccount>,
    last_read_ts: Option<i64>,
    has_children: bool,
    public_url: &str,
) -> Value {
    let user = if let Some(uid) = c.user_id {
        User::find(uid).await.ok().flatten()
    } else {
        None
    };
    let mut user_json = user.as_ref().map(|u| user_to_json(u, public_url));
    if let (Some(u), Some(Value::Object(m))) = (&user, &mut user_json) {
        if let Ok(Some(acc)) = Account::query().filter(Account::user_id.eq(Some(u.id))).first().await {
            m.insert("account".into(), json!({
                "karma": acc.karma,
                "email": acc.email,
                "show_email": acc.has_preference(AccountPreferences::SHOW_EMAIL),
            }));
        }
    }

    let (nb_votes_for, nb_votes_against, vote_by_current) = if let Ok(mut conn) = redis::default_connection() {
        let k_for = format!("comments/{}/votes/for", c.id);
        let k_against = format!("comments/{}/votes/against", c.id);
        let nf: i64 = conn.scard(&k_for).await.unwrap_or(0);
        let na: i64 = conn.scard(&k_against).await.unwrap_or(0);
        let vbc = if let Some(acc) = viewer {
            let aid = acc.account.id.to_string();
            if conn.sismember(&k_for, &aid).await.unwrap_or(false) {
                Some("for")
            } else if conn.sismember(&k_against, &aid).await.unwrap_or(false) {
                Some("against")
            } else {
                None
            }
        } else {
            None
        };
        (nf, na, vbc)
    } else {
        (0, 0, None)
    };

    let now = Timestamp::now();
    let can_update = viewer.is_some_and(|acc| c.updatable_by(&acc.account, has_children, now));
    let can_destroy = viewer.is_some_and(|acc| c.destroyable_by(&acc.account));
    let can_vote = viewer.is_some_and(|acc| c.votable_by(&acc.account, vote_by_current.is_some(), now));
    let read_by_current = match (viewer, last_read_ts, c.created_at) {
        (None, _, _) => true,
        (Some(_), Some(r), Some(ct)) => r >= ct.as_second(),
        _ => false,
    };

    let content_type = node_content_json
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("News");

    json!({
        "id": c.id,
        "node_id": c.node_id,
        "user_id": c.user_id,
        "user": user_json,
        "user_name": user.as_ref().map(|u| u.display_name().to_string()).unwrap_or_default(),
        "state": c.state,
        "deleted": c.is_deleted(),
        "title": c.title,
        "score": c.score,
        "bound_score": c.bound_score(),
        "root": c.is_root(),
        "parent_id": c.parent_id(),
        "body": c.body,
        "wiki_body": c.wiki_body,
        "created_at": c.created_at.map(|t| t.to_string()),
        "updated_at": c.updated_at.map(|t| t.to_string()),
        "nb_votes_for": nb_votes_for,
        "nb_votes_against": nb_votes_against,
        "vote_by_current": vote_by_current,
        "read_by_current": read_by_current,
        "can_update": can_update,
        "can_destroy": can_destroy,
        "can_vote": can_vote,
        "content_type": content_type,
        "content": node_content_json,
        "node": {
            "id": c.node_id,
            "content": node_content_json,
        }
    })
}

// =============================================================================
// 1. HomeController
// =============================================================================

pub async fn home_index(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Accueil".to_string(), "LinuxFr.org".to_string()];

    let sections: Vec<Value> = Section::published()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|s| json!({ "id": s.id, "title": s.title, "slug": s.cached_slug, "cached_slug": s.cached_slug, "image": s.image_path() }))
        .collect();

    let mut types: Vec<&'static str> = if let Some(ref acc) = ctx.current_account {
        acc.account.types_on_home().into_iter().map(|k| k.as_str()).collect()
    } else {
        Vec::new()
    };
    if types.is_empty() {
        types = ContentKind::DEFAULT_HOME_TYPES.iter().map(|k| k.as_str()).collect();
    }

    let default_order = if ctx
        .current_account
        .as_ref()
        .is_some_and(|a| a.account.has_preference(AccountPreferences::SORT_BY_DATE_ON_HOME))
    {
        "created_at"
    } else {
        "interest"
    };
    let raw_order = query_param(&request, "order");
    let order = match raw_order.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => default_order,
    };

    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, total) = query_public_nodes(&types, order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;

    let ppp = match redis::get(Node::PPP_REDIS_KEY).await {
        Ok(Some(id_str)) => {
            if let Ok(nid) = id_str.parse::<i32>() {
                if let Ok(Some(node)) = Node::find(nid).await {
                    build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, false).await
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    };

    let banner = match redis::lrange(Banner::REDIS_LIST_KEY, 0, -1).await {
        Ok(ids) if !ids.is_empty() => {
            let idx = (Timestamp::now().subsec_nanosecond().unsigned_abs() as usize) % ids.len();
            if let Ok(bid) = ids[idx].parse::<i32>() {
                Banner::find(bid).await.ok().flatten().and_then(|b| b.content)
            } else {
                None
            }
        }
        _ => None,
    };

    let poll = if let Ok(Some(p)) = Poll::current().await {
        let answers = PollAnswer::query()
            .filter(PollAnswer::poll_id.eq(p.id))
            .order_by(PollAnswer::position.asc())
            .get()
            .await
            .unwrap_or_default();
        let total_votes: i64 = answers.iter().map(|a| i64::from(a.votes)).sum();
        let ip = request.ip().to_string();
        let has_voted = redis::exists(p.voter_ip_redis_key(&ip)).await.unwrap_or(false);
        let answers_json: Vec<Value> = answers
            .iter()
            .map(|a| json!({
                "id": a.id,
                "answer": a.answer,
                "formatted": format_poll_answer(&a.answer),
                "votes": a.votes,
                "position": a.position,
                "percent": a.percent_formatted(total_votes),
            }))
            .collect();
        Some(json!({
            "id": p.id,
            "title": p.title,
            "slug": p.cached_slug,
            "cached_slug": p.cached_slug,
            "answers": answers_json,
            "total_votes": total_votes,
            "published": true,
            "answerable": !has_voted,
        }))
    } else {
        None
    };

    let pagination = PaginationData::build("/", page, total, PER_PAGE);
    ctx.feeds.push(("/news.atom".to_string(), "Flux Atom des dépêches".to_string()));

    render_view(
        "home.index",
        &ctx,
        json!({
            "controller_name": "home",
            "action_name": "index",
            "current_path": request.path(),
            "sections": sections,
            "order": order,
            "ppp": ppp,
            "banner": banner,
            "poll": poll,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

// =============================================================================
// 2. SectionsController
// =============================================================================

pub async fn sections_index(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les sections".to_string(), "LinuxFr.org".to_string()];
    let sections: Vec<Value> = Section::published()
        .await?
        .into_iter()
        .map(|s| json!({ "id": s.id, "title": s.title, "slug": s.cached_slug, "cached_slug": s.cached_slug, "image": s.image_path() }))
        .collect();
    render_view(
        "sections.index",
        &ctx,
        json!({
            "controller_name": "sections",
            "action_name": "index",
            "current_path": request.path(),
            "sections": sections,
        }),
    )
}

pub async fn sections_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let (id_part, ext) = strip_format(&raw_id, &["atom"]);
    let Some(section) = find_section_by_param(id_part).await? else {
        return Ok(error_404());
    };
    let is_atom = request_wants_atom(&request, ext);
    let canonical = if is_atom {
        format!("/sections/{}.atom", section.cached_slug)
    } else {
        format!("/sections/{}", section.cached_slug)
    };
    if request.path() != canonical {
        return Ok(Redirect::to(&canonical).permanent().into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![section.title.clone(), "LinuxFr.org".to_string()];
    let sections: Vec<Value> = Section::published()
        .await?
        .into_iter()
        .map(|s| json!({ "id": s.id, "title": s.title, "slug": s.cached_slug, "cached_slug": s.cached_slug, "image": s.image_path() }))
        .collect();

    let raw_order = query_param(&request, "order");
    let order = match raw_order.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let sid = section.id;

    let total: i64 = db::query!(
        "SELECT COUNT(*) FROM nodes INNER JOIN news ON nodes.content_id = news.id \
         WHERE nodes.content_type = 'News' AND nodes.public = 1 AND news.section_id = {sid}"
    )
    .scalar()
    .await?
    .unwrap_or(0);

    let limit = PER_PAGE as u64;
    let raw_nodes = match order {
        "score" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN news ON nodes.content_id = news.id \
             WHERE nodes.content_type = 'News' AND nodes.public = 1 AND news.section_id = {sid} \
             ORDER BY nodes.score DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "interest" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN news ON nodes.content_id = news.id \
             WHERE nodes.content_type = 'News' AND nodes.public = 1 AND news.section_id = {sid} \
             ORDER BY nodes.interest DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "last_commented_at" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN news ON nodes.content_id = news.id \
             WHERE nodes.content_type = 'News' AND nodes.public = 1 AND news.section_id = {sid} \
             ORDER BY nodes.last_commented_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "comments_count" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN news ON nodes.content_id = news.id \
             WHERE nodes.content_type = 'News' AND nodes.public = 1 AND news.section_id = {sid} \
             ORDER BY nodes.comments_count DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        _ => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN news ON nodes.content_id = news.id \
             WHERE nodes.content_type = 'News' AND nodes.public = 1 AND news.section_id = {sid} \
             ORDER BY nodes.created_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
    };
    let news_list = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build(&format!("/sections/{}", section.cached_slug), page, total, PER_PAGE);

    let sec_val = json!({
        "id": section.id,
        "title": section.title,
        "slug": section.cached_slug,
        "cached_slug": section.cached_slug,
        "image": section.image_path(),
    });
    let payload = json!({
        "controller_name": "sections",
        "action_name": "show",
        "current_path": request.path(),
        "section": sec_val,
        "sections": sections,
        "order": order,
        "news_list": news_list,
        "news": news_list,
        "pagination": pagination,
    });

    if is_atom {
        render_format("sections.show_atom", "application/atom+xml; charset=utf-8", &ctx, payload)
    } else {
        render_view("sections.show", &ctx, payload)
    }
}

// =============================================================================
// 3. NewsController & LinksController
// =============================================================================

pub async fn news_index(request: Request) -> laravel::Result<Response> {
    if request_wants_atom(&request, None) {
        return news_index_atom(request).await;
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les dépêches".to_string(), "LinuxFr.org".to_string()];
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, total) = query_public_nodes(&["News"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build("/news", page, total, PER_PAGE);
    render_view(
        "news.index",
        &ctx,
        json!({
            "controller_name": "news",
            "action_name": "index",
            "current_path": request.path(),
            "order": order,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

pub async fn news_index_atom(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, _) = query_public_nodes(&["News"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, None, &ctx.public_url).await;
    render_format(
        "news.index_atom",
        "application/atom+xml; charset=utf-8",
        &ctx,
        json!({ "nodes": nodes }),
    )
}

pub async fn static_public_html(request: Request) -> Response {
    try_serve_public_file(request.path()).unwrap_or_else(error_404)
}

fn try_serve_public_file(req_path: &str) -> Option<Response> {
    let rel = req_path.trim_start_matches('/');
    if rel.is_empty() || rel.contains("..") || rel.contains('\\') {
        return None;
    }
    let public_root = std::fs::canonicalize("public")
        .or_else(|_| std::fs::canonicalize("../public"))
        .ok()?;
    let target = std::fs::canonicalize(public_root.join(rel)).ok()?;
    if !target.starts_with(&public_root) || !target.is_file() {
        return None;
    }
    let bytes = std::fs::read(&target).ok()?;
    let content_type = match target.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "png" => "image/png",
        "gif" => "image/gif",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "css" => "text/css; charset=utf-8",
        "js" => "application/javascript; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "eot" => "application/vnd.ms-fontobject",
        _ => "application/octet-stream",
    };
    Some(([(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

pub async fn news_calendar(
    Params((year_str, month_str, day_str)): Params<(String, String, String)>,
    request: Request,
) -> laravel::Result<Response> {
    let parsed = (|| -> Option<Date> {
        let year = year_str.parse::<i16>().ok()?;
        if !(1900..=2099).contains(&year) {
            return None;
        }
        let month = month_str.parse::<i8>().ok()?;
        let day = day_str.parse::<i8>().ok()?;
        Date::new(year, month, day).ok()
    })();
    let Some(date) = parsed else {
        if let Some(resp) = try_serve_public_file(request.path()) {
            return Ok(resp);
        }
        return Ok(error_404());
    };
    let (year, month, day) = (date.year(), date.month(), date.day());

    let paris = TimeZone::get("Europe/Paris").unwrap_or(TimeZone::UTC);
    let start_ts = date
        .to_zoned_datetime(paris.clone())
        .map(|z| z.timestamp())
        .unwrap_or_else(|_| Timestamp::now());
    let end_ts = start_ts.plus(1.day());

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![format!("Les dépêches du {day}/{month}/{year}"), "LinuxFr.org".to_string()];

    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let limit = PER_PAGE as u64;
    let total: i64 = db::query!(
        "SELECT COUNT(*) FROM nodes WHERE public = 1 AND content_type = 'News' AND created_at >= {start_ts} AND created_at < {end_ts}"
    )
    .scalar()
    .await?
    .unwrap_or(0);
    let raw_nodes = db::query!(
        "SELECT * FROM nodes WHERE public = 1 AND content_type = 'News' AND created_at >= {start_ts} AND created_at < {end_ts} \
         ORDER BY created_at DESC LIMIT {limit} OFFSET {offset}"
    )
    .select_as::<Node>()
    .await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build(&format!("/{year}/{month}/{day}"), page, total, PER_PAGE);

    render_view(
        "news.calendar",
        &ctx,
        json!({
            "controller_name": "news",
            "action_name": "calendar",
            "current_path": request.path(),
            "year": year,
            "month": month,
            "day": day,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

pub async fn news_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let (id_part, ext) = strip_format(&raw_id, &["md"]);
    let Some(news) = find_news_by_param(id_part).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    let acc_ref = ctx.current_account.as_ref().map(|a| &a.account);
    if !news.viewable_by(acc_ref) {
        return Ok(error_403());
    }
    if news.is_draft() {
        return Ok(Redirect::to(&format!("/redaction/news/{}", news.cached_slug)).into_response());
    }
    if matches!(news.state, NewsState::Deleted | NewsState::Refused) {
        return Ok(Redirect::to(&format!("/moderation/news/{}", news.cached_slug)).into_response());
    }

    let is_md = request_wants_md(&request, ext);
    let canonical = if is_md {
        format!("/news/{}.md", news.cached_slug)
    } else {
        format!("/news/{}", news.cached_slug)
    };
    if request.path() != canonical {
        return Ok(Redirect::to(&canonical).permanent().into_response());
    }

    let Some(node) = find_node_for_content("News", news.id).await? else {
        return Ok(error_404());
    };
    if !is_md {
        if let Some(ref acc) = ctx.current_account {
            mark_node_read(node.id, acc.account.id).await;
        }
    }

    let mut item = build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, true)
        .await
        .unwrap_or_else(|| json!({ "id": news.id, "title": news.title }));

    if is_md {
        let paragraphs = crate::models::Paragraph::query()
            .filter(crate::models::Paragraph::news_id.eq(news.id))
            .order_by(crate::models::Paragraph::position.asc())
            .get()
            .await
            .unwrap_or_default();
        let wiki_body: String = paragraphs
            .iter()
            .filter(|p| !matches!(p.second_part, Some(true)))
            .filter_map(|p| p.wiki_body.as_deref())
            .collect::<Vec<_>>()
            .join("\n\n");
        let wiki_second_part: String = paragraphs
            .iter()
            .filter(|p| matches!(p.second_part, Some(true)))
            .filter_map(|p| p.wiki_body.as_deref())
            .collect::<Vec<_>>()
            .join("\n\n");
        if let Some(m) = item.as_object_mut() {
            m.insert("wiki_body".into(), json!(wiki_body));
            m.insert("wiki_second_part".into(), json!(wiki_second_part));
        }
        return render_format("news.show_md", "text/markdown; charset=utf-8", &ctx, json!({ "news": item }));
    }

    let content_for_comments = item.get("node").and_then(|n| n.get("content")).cloned().unwrap_or(Value::Null);
    let threads = load_comment_threads_json(node.id, &content_for_comments, ctx.current_account.as_ref(), &ctx.public_url).await?;
    if let Some(m) = item.get_mut("node").and_then(Value::as_object_mut) {
        m.insert("threads".into(), json!(threads));
    }

    ctx.titles = vec![news.title.clone(), "LinuxFr.org".to_string()];
    let mut resp = render_view(
        "news.show",
        &ctx,
        json!({
            "controller_name": "news",
            "action_name": "show",
            "current_path": request.path(),
            "news": item,
        }),
    )?;
    if let Ok(val) = header::HeaderValue::from_str(&format!("<{}/news/{}>; rel=\"canonical\"", ctx.public_url, news.cached_slug)) {
        resp.headers_mut().insert(header::LINK, val);
    }
    Ok(resp)
}

pub async fn news_new(request: Request) -> laravel::Result<Response> {
    let sections = Section::published().await?;
    if sections.is_empty() {
        if let Ok(session) = request.session() {
            session.flash("alert", "Désolé, il n’est pas possible de proposer une dépêche en l’absence de sections");
        }
        return Ok(Redirect::to("/").into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Proposer une dépêche".to_string(), "LinuxFr.org".to_string()];

    let langs = load_langs_list().await;
    let draft_news: Vec<Value> = News::query()
        .filter(News::state.eq(NewsState::Draft))
        .order_by(News::updated_at.desc())
        .get()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|n| json!({ "id": n.id, "title": n.title, "slug": n.cached_slug, "cached_slug": n.cached_slug }))
        .collect();
    let sections_json: Vec<Value> = sections
        .into_iter()
        .map(|s| json!({ "id": s.id, "title": s.title }))
        .collect();

    render_view(
        "news.new",
        &ctx,
        json!({
            "controller_name": "news",
            "action_name": "new",
            "current_path": request.path(),
            "news": { "new_record": true, "cc_licensed": true, "links": [{}, {}, {}, {}, {}, {}] },
            "sections_published": sections_json,
            "sections": sections_json,
            "langs": langs,
            "draft_news": draft_news,
            "preview_mode": false,
        }),
    )
}

#[derive(Debug, Deserialize, Default)]
struct NewsLinkInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    lang: String,
}

#[derive(Debug, Deserialize, Default)]
struct NewsFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    section_id: String,
    #[serde(default)]
    author_name: String,
    #[serde(default)]
    author_email: String,
    #[serde(default)]
    wiki_body: String,
    #[serde(default)]
    wiki_second_part: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    urgent: String,
    #[serde(default)]
    cc_licensed: String,
    #[serde(default)]
    pot_de_miel: String,
    #[serde(default)]
    links_attributes: BTreeMap<String, NewsLinkInput>,
}

#[derive(Debug, Deserialize, Default)]
struct NewsSubmitForm {
    #[serde(default)]
    news: NewsFieldsInput,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    commit: String,
}

pub async fn news_create(request: Request) -> laravel::Result<Response> {
    let form: NewsSubmitForm = parse_form_input(&request);
    let n = form.news;

    // Honeypot check
    if !n.pot_de_miel.trim().is_empty() {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let mut title_counts: HashMap<String, usize> = HashMap::new();
    for l in n.links_attributes.values() {
        let t = l.title.trim();
        if !t.is_empty() {
            *title_counts.entry(t.to_string()).or_insert(0) += 1;
        }
    }
    if title_counts.values().any(|&c| c >= 3) {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    let preview_mode = form.commit == "Prévisualiser";
    let title = n.title.trim().to_string();
    let section_id: i32 = n.section_id.trim().parse().unwrap_or(0);
    let author_name = if let Some(ref acc) = ctx.current_account {
        acc.user.as_ref().map(|u| u.display_name().to_string()).unwrap_or_else(|| acc.account.login.clone())
    } else {
        n.author_name.trim().to_string()
    };
    let author_email = if let Some(ref acc) = ctx.current_account {
        acc.account.email.clone()
    } else {
        n.author_email.trim().to_string()
    };
    let cc_licensed = n.cc_licensed == "1" || n.cc_licensed == "true" || n.cc_licensed == "on";
    let is_urgent = n.urgent == "1" || n.urgent == "true" || n.urgent == "on";

    let mut errors: Vec<String> = Vec::new();
    if title.is_empty() {
        errors.push("Le titre est obligatoire".to_string());
    } else if title.chars().count() > News::MAX_TITLE_LEN {
        errors.push("Le titre est trop long".to_string());
    }
    let section = if section_id > 0 { Section::find(section_id).await? } else { None };
    if section.is_none() {
        errors.push("Veuillez choisir une section pour cette dépêche".to_string());
    }
    if n.wiki_body.trim().is_empty() {
        errors.push("Nous n’acceptons pas les dépêches vides".to_string());
    }
    if author_name.is_empty() {
        errors.push("Veuillez entrer votre nom".to_string());
    } else if author_name.chars().count() > News::MAX_AUTHOR_NAME_LEN {
        errors.push("Le nom de l’auteur est trop long".to_string());
    }
    if author_email.is_empty() {
        errors.push("Veuillez entrer votre adresse de courriel".to_string());
    } else if author_email.chars().count() > News::MAX_AUTHOR_EMAIL_LEN {
        errors.push("L’adresse de courriel de l’auteur est trop longue".to_string());
    }

    let valid_langs = valid_lang_codes().await;
    let mut links_to_save: Vec<(String, String, String)> = Vec::new();
    for l in n.links_attributes.values() {
        let raw_url = l.url.trim();
        if raw_url.is_empty() {
            continue;
        }
        let l_title = l.title.trim().to_string();
        if l_title.is_empty() {
            errors.push("Un lien doit obligatoirement avoir un titre".to_string());
        } else if l_title.chars().count() > Link::MAX_TITLE_LEN {
            errors.push("Le titre du lien est trop long".to_string());
        }
        let normalized = UriValidator::before_validation(Some(raw_url), None).unwrap_or_default();
        if !UriValidator::is_valid(&normalized, Some(&["http", "https", "ftp", "git", "irc", "ircs", "xmpp"]), "") {
            errors.push("L'adresse n'est pas valide".to_string());
        }
        let final_url = UriValidator::after_validation(Some(&normalized)).unwrap_or(normalized);
        let lang = if valid_langs.contains(&l.lang) { l.lang.clone() } else { "fr".to_string() };
        links_to_save.push((l_title, final_url, lang));
    }

    let body_html = pipeline::wikify_ndm(&pipeline::render_async(&n.wiki_body, &PipelineContext::default()).await);
    let second_part_html = if n.wiki_second_part.trim().is_empty() {
        String::new()
    } else {
        pipeline::wikify_ndm(&pipeline::render_async(&n.wiki_second_part, &PipelineContext::with_toc()).await)
    };

    if !preview_mode && errors.is_empty() {
        let now = Timestamp::now();
        let slug = unique_slug("news", &slugify(&title)).await;
        let owner_user_id: Option<i32> = if let Some(ref acc) = ctx.current_account {
            acc.account.user_id
        } else {
            Account::query()
                .filter(Account::email.eq(&author_email))
                .first()
                .await?
                .and_then(|a| a.user_id)
        };

        let news_id = db::query!(
            "INSERT INTO news (state, title, cached_slug, section_id, author_name, author_email, body, second_part, created_at, updated_at, submitted_at) \
             VALUES ('candidate', {title}, {slug}, {section_id}, {author_name}, {author_email}, {body_html}, {second_part_html}, {now}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        let interest = Node::compute_interest_value(0, ContentKind::News.interest_coefficient(), now);
        let node_id = db::query!(
            "INSERT INTO nodes (content_id, content_type, user_id, public, cc_licensed, score, interest, comments_count, created_at, updated_at) \
             VALUES ({news_id}, 'News', {owner_user_id}, 0, {cc_licensed}, 0, {interest}, 0, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        let mut link_lines = Vec::new();
        for (lt, lu, ll) in &links_to_save {
            let lid = db::query!(
                "INSERT INTO links (news_id, title, url, lang, created_at, updated_at) VALUES ({news_id}, {lt}, {lu}, {ll}, {now}, {now})"
            )
            .insert_returning_id()
            .await?
            .unwrap_or(0) as i32;
            let _ = redis::set(Link::url_redis_key(lid), lu.as_str()).await;
            link_lines.push(format!("[{ll}] {lt}\u{00a0}: {lu}"));
        }

        if !n.wiki_body.trim().is_empty() {
            let wb = &n.wiki_body;
            let _ = db::query!(
                "INSERT INTO paragraphs (news_id, position, second_part, body, wiki_body) VALUES ({news_id}, 1, 0, {body_html}, {wb})"
            )
            .insert()
            .await;
        }
        if !n.wiki_second_part.trim().is_empty() {
            let wsp = &n.wiki_second_part;
            let _ = db::query!(
                "INSERT INTO paragraphs (news_id, position, second_part, body, wiki_body) VALUES ({news_id}, 1, 1, {second_part_html}, {wsp})"
            )
            .insert()
            .await;
        }

        let sec_title = section.as_ref().map(|s| s.title.as_str()).unwrap_or("");
        let ver_title = format!("{sec_title} : {title}");
        let links_text = link_lines.join("\n");
        let wb = &n.wiki_body;
        let wsp = &n.wiki_second_part;
        let _ = db::query!(
            "INSERT INTO news_versions (news_id, user_id, version, title, body, second_part, links, created_at) \
             VALUES ({news_id}, {owner_user_id}, 1, {ver_title}, {wb}, {wsp}, {links_text}, {now})"
        )
        .insert()
        .await;

        if is_urgent {
            let _ = redis::sadd(News::URGENT_REDIS_SET, news_id.to_string()).await;
        }
        if let Some(ref acc) = ctx.current_account {
            if !form.tags.trim().is_empty() {
                apply_tags_to_node(node_id, &form.tags, acc).await;
            }
        }

        if let Ok(session) = request.session() {
            session.flash(
                "notice",
                "Votre proposition de dépêche a bien été soumise, et sera modérée dans les heures ou les jours à venir",
            );
        }
        return Ok(Redirect::to("/news").into_response());
    }

    ctx.titles = vec!["Proposer une dépêche".to_string(), "LinuxFr.org".to_string()];
    let sections_json: Vec<Value> = Section::published()
        .await?
        .into_iter()
        .map(|s| json!({ "id": s.id, "title": s.title, "slug": s.cached_slug, "image": s.image_path() }))
        .collect();
    let langs = load_langs_list().await;
    let preview_tags: Vec<String> = TagList::parse(&form.tags).0;
    let preview_links: Vec<Value> = links_to_save
        .iter()
        .map(|(t, u, l)| json!({ "title": t, "url": u, "lang": l }))
        .collect();
    let form_links: Vec<Value> = if n.links_attributes.is_empty() {
        vec![json!({}), json!({}), json!({}), json!({}), json!({}), json!({})]
    } else {
        n.links_attributes
            .values()
            .map(|l| json!({ "title": l.title, "url": l.url, "lang": l.lang }))
            .collect()
    };

    let news_val = json!({
        "new_record": true,
        "valid": errors.is_empty(),
        "errors": errors,
        "title": title,
        "section_id": section_id,
        "section": section.map(|s| json!({ "id": s.id, "title": s.title, "slug": s.cached_slug, "image": s.image_path() })).unwrap_or_else(|| json!({ "id": 0, "title": "", "slug": "", "image": "" })),
        "author_name": author_name,
        "author_email": author_email,
        "wiki_body": n.wiki_body,
        "wiki_second_part": n.wiki_second_part,
        "body": body_html,
        "second_part": second_part_html,
        "message": n.message,
        "urgent": is_urgent,
        "cc_licensed": cc_licensed,
        "links": if preview_mode && errors.is_empty() { preview_links } else { form_links },
        "node": {
            "id": 0,
            "cc_licensed": cc_licensed,
            "preview_tags": preview_tags,
            "score": 0,
            "comments_count": 0,
        }
    });

    render_view(
        "news.new",
        &ctx,
        json!({
            "controller_name": "news",
            "action_name": "new",
            "current_path": request.path(),
            "news": news_val,
            "sections_published": sections_json,
            "sections": sections_json,
            "langs": langs,
            "tags_param": form.tags,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn links_show(Params(id): Params<i32>) -> laravel::Result<Redirect> {
    let url = redis::get(Link::url_redis_key(id)).await.ok().flatten();
    if let Some(target) = url.filter(|u| !u.is_empty()) {
        let _ = redis::incr(Link::hits_redis_key(id), 1i64).await;
        Ok(Redirect::to(&target))
    } else {
        Ok(Redirect::to("/"))
    }
}

// =============================================================================
// 4. UsersController
// =============================================================================

async fn load_user_sidebar(user: &User, ctx: &LayoutContext) -> laravel::Result<(Value, Vec<Value>)> {
    let u_acc = Account::query().filter(Account::user_id.eq(Some(user.id))).first().await?;
    let viewer = ctx.current_account.as_ref().map(|a| &a.account);
    let viewable_acc = u_acc.as_ref().is_some_and(|a| a.viewable_by(viewer));

    let account_json = if let Some(ref a) = u_acc {
        let uid = user.id;
        let has_contents: bool = db::query!(
            "SELECT COUNT(*) FROM nodes WHERE user_id = {uid} AND public = 1"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0)
            > 0;
        let plonked = redis::exists(format!("plonk/{}", a.id)).await.unwrap_or(false);
        let blocked = redis::exists(format!("block/{}", a.id)).await.unwrap_or(false);
        let logs_json: Vec<Value> = if viewable_acc && viewer.is_some_and(Account::is_amr) {
            let aid = a.id;
            let logs = db::query!(
                "SELECT id, description, created_at, user_id FROM logs WHERE account_id = {aid} ORDER BY created_at DESC LIMIT 50"
            )
            .select()
            .await
            .unwrap_or_default();
            let mut lvec = Vec::with_capacity(logs.len());
            for row in logs {
                let desc: Option<String> = row.try_get("description").ok();
                let created_at: Option<Timestamp> = row.try_get("created_at").ok();
                let actor_uid: Option<i32> = row.try_get("user_id").ok();
                let actor = if let Some(auid) = actor_uid {
                    User::find(auid).await.ok().flatten().map(|u| json!({ "name": u.display_name() }))
                } else {
                    None
                };
                lvec.push(json!({
                    "description": desc,
                    "created_at": created_at.map(|t| t.to_string()),
                    "user": actor,
                }));
            }
            lvec
        } else {
            Vec::new()
        };

        Some(json!({
            "id": a.id,
            "login": a.login,
            "email": a.email,
            "karma": a.karma,
            "min_karma": a.min_karma,
            "max_karma": a.max_karma,
            "active_for_authentication": a.is_active_for_authentication(),
            "viewable_by_current": viewable_acc,
            "display_role": a.role.display_fr(has_contents),
            "current_sign_in_at": a.current_sign_in_at.map(|t| t.to_string()),
            "display_last_seen_on": a.display_last_seen_on(laravel::time::today()),
            "plonked": plonked,
            "blocked": blocked,
            "logs": logs_json,
        }))
    } else {
        None
    };

    let uid = user.id;
    let mut ujson = user_to_json(user, &ctx.public_url);
    if let Some(m) = ujson.as_object_mut() {
        m.insert("account".into(), json!(account_json));
        if viewer.is_some_and(Account::is_amr) {
            let comments_count: i64 = db::query!("SELECT COUNT(*) FROM comments WHERE user_id = {uid}").scalar().await?.unwrap_or(0);
            let published_comments_count: i64 = db::query!("SELECT COUNT(*) FROM comments WHERE user_id = {uid} AND state = 'published'").scalar().await?.unwrap_or(0);
            let nodes_count: i64 = db::query!("SELECT COUNT(*) FROM nodes WHERE user_id = {uid}").scalar().await?.unwrap_or(0);
            let visible_nodes_count: i64 = db::query!("SELECT COUNT(*) FROM nodes WHERE user_id = {uid} AND public = 1").scalar().await?.unwrap_or(0);
            let taggings_count: i64 = db::query!("SELECT COUNT(*) FROM taggings WHERE user_id = {uid}").scalar().await?.unwrap_or(0);
            let news_versions_count: i64 = db::query!("SELECT COUNT(*) FROM news_versions WHERE user_id = {uid}").scalar().await?.unwrap_or(0);
            let wiki_versions_count: i64 = db::query!("SELECT COUNT(*) FROM wiki_versions WHERE user_id = {uid}").scalar().await?.unwrap_or(0);
            m.insert("comments_count".into(), json!(comments_count));
            m.insert("published_comments_count".into(), json!(published_comments_count));
            m.insert("nodes_count".into(), json!(nodes_count));
            m.insert("visible_nodes_count".into(), json!(visible_nodes_count));
            m.insert("taggings_count".into(), json!(taggings_count));
            m.insert("news_versions_count".into(), json!(news_versions_count));
            m.insert("wiki_versions_count".into(), json!(wiki_versions_count));
        }
    }

    let recent_nodes = db::query!(
        "SELECT * FROM nodes WHERE user_id = {uid} AND public = 1 ORDER BY created_at DESC LIMIT 20"
    )
    .select_as::<Node>()
    .await
    .unwrap_or_default();
    let contents = load_hydrated_nodes(&recent_nodes).await;

    Ok((ujson, contents))
}

async fn users_nodes_action(
    raw_id: String,
    request: Request,
    kinds: &[&str],
    action_name: &str,
    template: &str,
    atom_template: Option<&str>,
    path_suffix: &str,
    force_atom: bool,
) -> laravel::Result<Response> {
    let (id_part, ext) = strip_format(&raw_id, &["atom"]);
    let Some(user) = find_user_by_param(id_part).await? else {
        return Ok(error_404());
    };
    let is_atom = force_atom || request_wants_atom(&request, ext);
    let canonical = format!(
        "/users/{}{}{}",
        user.cached_slug,
        path_suffix,
        if is_atom { ".atom" } else { "" }
    );
    if request.path() != canonical {
        return Ok(Redirect::to(&canonical).permanent().into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    if query_param(&request, "page").is_some() {
        ctx.dont_index = true;
    }
    let (ujson, contents) = load_user_sidebar(&user, &ctx).await?;
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, total) = query_public_nodes(kinds, order, Some(user.id), PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let base_url = format!("/users/{}{}", user.cached_slug, path_suffix);
    let pagination = PaginationData::build(&base_url, page, total, PER_PAGE);

    let payload = json!({
        "controller_name": "users",
        "action_name": action_name,
        "current_path": request.path(),
        "user": ujson,
        "contents": contents,
        "order": order,
        "nodes": nodes,
        "nodes_total_count": total,
        "pagination": pagination,
    });

    if is_atom {
        if let Some(atpl) = atom_template {
            return render_format(atpl, "application/atom+xml; charset=utf-8", &ctx, payload);
        }
    }
    render_view(template, &ctx, payload)
}

pub async fn users_show(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["News", "Diary"], "show", "users.show", Some("users.show_atom"), "", false).await
}
pub async fn users_news(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["News"], "news", "users.news", Some("news.index_atom"), "/news", false).await
}
pub async fn users_news_atom(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["News"], "news", "users.news", Some("news.index_atom"), "/news", true).await
}
pub async fn users_journaux(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["Diary"], "journaux", "users.journaux", Some("diaries.index_atom"), "/journaux", false).await
}
pub async fn users_journaux_atom(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["Diary"], "journaux", "users.journaux", Some("diaries.index_atom"), "/journaux", true).await
}
pub async fn users_liens(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["Bookmark"], "liens", "users.liens", Some("bookmarks.index_atom"), "/liens", false).await
}
pub async fn users_liens_atom(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["Bookmark"], "liens", "users.liens", Some("bookmarks.index_atom"), "/liens", true).await
}
pub async fn users_posts(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["Post"], "posts", "users.posts", Some("forums.index_atom"), "/posts", false).await
}
pub async fn users_posts_atom(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["Post"], "posts", "users.posts", Some("forums.index_atom"), "/posts", true).await
}
pub async fn users_suivi(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_nodes_action(id, request, &["Tracker"], "suivi", "users.suivi", None, "/suivi", false).await
}

pub async fn users_wiki(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let Some(user) = find_user_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let canonical = format!("/users/{}/wiki", user.cached_slug);
    if request.path() != canonical {
        return Ok(Redirect::to(&canonical).permanent().into_response());
    }
    let ctx = build_layout_context(&request).await?;
    let (ujson, contents) = load_user_sidebar(&user, &ctx).await?;
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let limit = PER_PAGE as u64;
    let uid = user.id;
    let total: i64 = db::query!("SELECT COUNT(*) FROM wiki_versions WHERE user_id = {uid}")
        .scalar()
        .await?
        .unwrap_or(0);
    let versions = db::query!(
        "SELECT * FROM wiki_versions WHERE user_id = {uid} ORDER BY created_at DESC LIMIT {limit} OFFSET {offset}"
    )
    .select_as::<WikiVersion>()
    .await?;
    let mut versions_json = Vec::with_capacity(versions.len());
    for v in versions {
        let wp = WikiPage::find(v.wiki_page_id).await.ok().flatten();
        versions_json.push(json!({
            "id": v.id,
            "version": v.version,
            "message": v.display_message(),
            "created_at": v.created_at.map(|t| t.to_string()),
            "wiki_page": wp.map(|w| json!({ "id": w.id, "title": w.title, "slug": w.cached_slug, "cached_slug": w.cached_slug })),
            "user": ujson,
        }));
    }
    let pagination = PaginationData::build(&canonical, page, total, PER_PAGE);
    render_view(
        "users.wiki",
        &ctx,
        json!({
            "controller_name": "users",
            "action_name": "wiki",
            "current_path": request.path(),
            "user": ujson,
            "contents": contents,
            "versions": versions_json,
            "pagination": pagination,
        }),
    )
}

pub async fn users_comments(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_comments_impl(raw_id, request, false).await
}

pub async fn users_comments_atom(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    users_comments_impl(raw_id, request, true).await
}

async fn users_comments_impl(raw_id: String, request: Request, force_atom: bool) -> laravel::Result<Response> {
    let (id_part, ext) = strip_format(&raw_id, &["atom"]);
    let Some(user) = find_user_by_param(id_part).await? else {
        return Ok(error_404());
    };
    let is_atom = force_atom || request_wants_atom(&request, ext);
    let canonical = format!(
        "/users/{}/comments{}",
        user.cached_slug,
        if is_atom { ".atom" } else { "" }
    );
    if request.path() != canonical {
        return Ok(Redirect::to(&canonical).permanent().into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.dont_index = true;
    let (ujson, contents) = load_user_sidebar(&user, &ctx).await?;
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let limit = PER_PAGE as u64;
    let uid = user.id;

    let total: i64 = db::query!("SELECT COUNT(*) FROM comments WHERE user_id = {uid} AND state = 'published'")
        .scalar()
        .await?
        .unwrap_or(0);
    let comments = db::query!(
        "SELECT * FROM comments WHERE user_id = {uid} AND state = 'published' ORDER BY created_at DESC LIMIT {limit} OFFSET {offset}"
    )
    .select_as::<Comment>()
    .await?;

    let mut comments_json = Vec::with_capacity(comments.len());
    for c in comments {
        let node_opt = Node::find(c.node_id).await.ok().flatten();
        let node_content = if let Some(ref n) = node_opt {
            build_render_item(n, ctx.current_account.as_ref(), &ctx.public_url, false)
                .await
                .unwrap_or_else(|| json!({ "id": n.id }))
        } else {
            json!({})
        };
        comments_json.push(comment_to_json(&c, &node_content, ctx.current_account.as_ref(), None, false, &ctx.public_url).await);
    }

    let pagination = PaginationData::build(&format!("/users/{}/comments", user.cached_slug), page, total, PER_PAGE);
    let payload = json!({
        "controller_name": "users",
        "action_name": "comments",
        "current_path": request.path(),
        "user": ujson,
        "contents": contents,
        "comments": comments_json,
        "comments_total_count": total,
        "pagination": pagination,
    });
    if is_atom {
        render_format("comments.index_atom", "application/atom+xml; charset=utf-8", &ctx, payload)
    } else {
        render_view("users.comments", &ctx, payload)
    }
}

// =============================================================================
// 5. DiariesController
// =============================================================================

pub async fn diaries_index(request: Request) -> laravel::Result<Response> {
    if request_wants_atom(&request, None) {
        return diaries_index_atom(request).await;
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les journaux".to_string(), "LinuxFr.org".to_string()];
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, total) = query_public_nodes(&["Diary"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build("/journaux", page, total, PER_PAGE);
    render_view(
        "diaries.index",
        &ctx,
        json!({
            "controller_name": "diaries",
            "action_name": "index",
            "current_path": request.path(),
            "order": order,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

pub async fn diaries_index_atom(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, _) = query_public_nodes(&["Diary"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, None, &ctx.public_url).await;
    render_format("diaries.index_atom", "application/atom+xml; charset=utf-8", &ctx, json!({ "nodes": nodes }))
}

pub async fn diaries_new(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !Diary::creatable_by(&auth.account) {
        return not_enough_karma(&ctx, "journaux");
    }
    ctx.titles = vec!["Écrire un journal".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "diaries.new",
        &ctx,
        json!({
            "controller_name": "diaries",
            "action_name": "new",
            "current_path": request.path(),
            "diary": { "new_record": true, "cc_licensed": true },
            "preview_mode": false,
        }),
    )
}

#[derive(Debug, Deserialize, Default)]
struct DiaryFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    wiki_body: String,
    #[serde(default)]
    cc_licensed: String,
}

#[derive(Debug, Deserialize, Default)]
struct DiaryForm {
    #[serde(default)]
    diary: DiaryFieldsInput,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    commit: String,
}

pub async fn diaries_create(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !Diary::creatable_by(&auth.account) {
        return not_enough_karma(&ctx, "journaux");
    }
    let form: DiaryForm = parse_form_input(&request);
    let preview_mode = form.commit == "Prévisualiser";
    let title = form.diary.title.trim().to_string();
    let wiki_body = form.diary.wiki_body.clone();
    let cc_licensed = form.diary.cc_licensed == "1" || form.diary.cc_licensed == "true" || form.diary.cc_licensed == "on";

    let mut errors = Vec::new();
    if title.is_empty() {
        errors.push("Le titre est obligatoire".to_string());
    } else if title.chars().count() > Diary::MAX_TITLE_LEN {
        errors.push("Le titre est trop long".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("Vous ne pouvez pas poster un journal vide".to_string());
    }

    let body_html = pipeline::render_async(&wiki_body, &PipelineContext::default()).await;
    let truncated_body = lf_truncate(&body_html, 80);

    if !preview_mode && errors.is_empty() {
        let now = Timestamp::now();
        let slug = unique_slug("diaries", &slugify(&title)).await;
        let owner_id = auth.account.user_id;
        let diary_id = db::query!(
            "INSERT INTO diaries (title, cached_slug, owner_id, body, wiki_body, truncated_body, created_at, updated_at) \
             VALUES ({title}, {slug}, {owner_id}, {body_html}, {wiki_body}, {truncated_body}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        let interest = Node::compute_interest_value(0, ContentKind::Diary.interest_coefficient(), now);
        let node_id = db::query!(
            "INSERT INTO nodes (content_id, content_type, user_id, public, cc_licensed, score, interest, comments_count, created_at, updated_at) \
             VALUES ({diary_id}, 'Diary', {owner_id}, 1, {cc_licensed}, 0, {interest}, 0, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        if !form.tags.trim().is_empty() {
            apply_tags_to_node(node_id, &form.tags, &auth).await;
        }
        let owner_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
        if let Ok(session) = request.session() {
            session.flash("notice", "Votre journal a bien été créé");
        }
        return Ok(Redirect::to(&format!("/users/{owner_slug}/journaux/{slug}")).into_response());
    }

    if !body_html.contains("<a ") {
        ctx.flash.insert(
            "alert".to_string(),
            "Votre journal ne contient pas de liens. Confirmez‑vous que cela est normal ?".to_string(),
        );
    }
    ctx.titles = vec!["Écrire un journal".to_string(), "LinuxFr.org".to_string()];
    let owner_json = auth.user.as_ref().map(|u| user_to_json(u, &ctx.public_url));
    let preview_tags: Vec<String> = TagList::parse(&form.tags).0;

    render_view(
        "diaries.new",
        &ctx,
        json!({
            "controller_name": "diaries",
            "action_name": "new",
            "current_path": request.path(),
            "diary": {
                "new_record": true,
                "valid": errors.is_empty(),
                "errors": errors,
                "title": title,
                "wiki_body": wiki_body,
                "body": body_html,
                "cc_licensed": cc_licensed,
                "owner": owner_json,
                "user": owner_json,
                "node": { "id": 0, "cc_licensed": cc_licensed, "preview_tags": preview_tags, "score": 0, "comments_count": 0 },
            },
            "tags_param": form.tags,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn diaries_show(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let (id_part, ext) = strip_format(&raw_id, &["md"]);
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(diary) = find_diary_by_param(user_opt.as_ref().map(|u| u.id), id_part).await? else {
        return Ok(error_404());
    };
    let owner = if let Some(oid) = diary.owner_id {
        User::find(oid).await?
    } else {
        None
    };
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    let is_md = request_wants_md(&request, ext);
    let canonical = format!("/users/{owner_slug}/journaux/{}{}", diary.cached_slug, if is_md { ".md" } else { "" });
    if request.path() != canonical {
        return Ok(Redirect::to(&canonical).permanent().into_response());
    }

    let Some(node) = find_node_for_content("Diary", diary.id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    let is_admin = ctx.current_account.as_ref().is_some_and(|a| a.account.is_admin());
    if !node.public && !is_admin {
        return Ok(error_403());
    }
    if !node.public {
        ctx.flash.insert(
            "alert".to_string(),
            "Attention, ce journal a été supprimé et n’est visible que par l’équipe d'administration".to_string(),
        );
    }
    if !is_md {
        if let Some(ref acc) = ctx.current_account {
            mark_node_read(node.id, acc.account.id).await;
        }
    }

    let mut item = build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, true)
        .await
        .unwrap_or_else(|| json!({ "id": diary.id, "title": diary.title }));

    if is_md {
        return render_format("diaries.show_md", "text/markdown; charset=utf-8", &ctx, json!({ "diary": item }));
    }

    let content_for_comments = item.get("node").and_then(|n| n.get("content")).cloned().unwrap_or(Value::Null);
    let threads = load_comment_threads_json(node.id, &content_for_comments, ctx.current_account.as_ref(), &ctx.public_url).await?;
    if let Some(m) = item.get_mut("node").and_then(Value::as_object_mut) {
        m.insert("threads".into(), json!(threads));
    }

    ctx.titles = vec![diary.title.clone(), "LinuxFr.org".to_string()];
    let mut resp = render_view(
        "diaries.show",
        &ctx,
        json!({
            "controller_name": "diaries",
            "action_name": "show",
            "current_path": request.path(),
            "diary": item,
        }),
    )?;
    if let Ok(val) = header::HeaderValue::from_str(&format!("<{}/users/{owner_slug}/journaux/{}>; rel=\"canonical\"", ctx.public_url, diary.cached_slug)) {
        resp.headers_mut().insert(header::LINK, val);
    }
    Ok(resp)
}

pub async fn diaries_edit(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(diary) = find_diary_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !diary.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Éditer un journal".to_string(), "LinuxFr.org".to_string()];
    let owner = if let Some(oid) = diary.owner_id { User::find(oid).await? } else { None };
    let forums: Vec<(String, i32)> = Forum::active_sorted()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.title, f.id))
        .collect();
    render_view(
        "diaries.edit",
        &ctx,
        json!({
            "controller_name": "diaries",
            "action_name": "edit",
            "current_path": request.path(),
            "diary": {
                "id": diary.id,
                "new_record": false,
                "title": diary.title,
                "slug": diary.cached_slug,
                "cached_slug": diary.cached_slug,
                "wiki_body": diary.wiki_body,
                "body": diary.body,
                "owner": owner.as_ref().map(|u| user_to_json(u, &ctx.public_url)),
            },
            "forums_select_list": forums,
            "preview_mode": false,
        }),
    )
}

pub async fn diaries_update(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(diary) = find_diary_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !diary.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let form: DiaryForm = parse_form_input(&request);
    let preview_mode = form.commit == "Prévisualiser";
    let title = form.diary.title.trim().to_string();
    let wiki_body = form.diary.wiki_body.clone();
    let mut errors = Vec::new();
    if title.is_empty() {
        errors.push("Le titre est obligatoire".to_string());
    } else if title.chars().count() > Diary::MAX_TITLE_LEN {
        errors.push("Le titre est trop long".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("Vous ne pouvez pas poster un journal vide".to_string());
    }

    let body_html = pipeline::render_async(&wiki_body, &PipelineContext::default()).await;
    let truncated_body = lf_truncate(&body_html, 80);
    let owner = if let Some(oid) = diary.owner_id { User::find(oid).await? } else { None };
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");

    if !preview_mode && errors.is_empty() {
        let now = Timestamp::now();
        let did = diary.id;
        db::query!(
            "UPDATE diaries SET title = {title}, body = {body_html}, wiki_body = {wiki_body}, truncated_body = {truncated_body}, updated_at = {now} WHERE id = {did}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash("notice", "Le journal a bien été modifié");
        }
        return Ok(Redirect::to(&format!("/users/{owner_slug}/journaux/{}", diary.cached_slug)).into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    if !errors.is_empty() {
        ctx.flash.insert("alert".to_string(), "Impossible d'enregistrer ce journal".to_string());
    }
    ctx.titles = vec!["Éditer un journal".to_string(), "LinuxFr.org".to_string()];
    let forums: Vec<(String, i32)> = Forum::active_sorted()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.title, f.id))
        .collect();
    render_view(
        "diaries.edit",
        &ctx,
        json!({
            "controller_name": "diaries",
            "action_name": "edit",
            "current_path": request.path(),
            "diary": {
                "id": diary.id,
                "new_record": false,
                "valid": errors.is_empty(),
                "errors": errors,
                "title": title,
                "slug": diary.cached_slug,
                "cached_slug": diary.cached_slug,
                "wiki_body": wiki_body,
                "body": body_html,
                "owner": owner.as_ref().map(|u| user_to_json(u, &ctx.public_url)),
            },
            "forums_select_list": forums,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn diaries_destroy(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(diary) = find_diary_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !diary.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let did = diary.id;
    db::query!("UPDATE nodes SET public = 0 WHERE content_type = 'Diary' AND content_id = {did}")
        .update()
        .await?;
    let ctx = build_layout_context(&request).await?;
    let owner = if let Some(oid) = diary.owner_id { User::find(oid).await? } else { None };
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    push_amr_board_notification(&format!(
        "Le journal {}/users/{owner_slug}/journaux/{} a été supprimé par {actor_name} {}/users/{actor_slug}",
        ctx.public_url, diary.cached_slug, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "Le journal a bien été supprimé");
    }
    Ok(Redirect::to("/journaux").into_response())
}

pub async fn diaries_convert(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(diary) = find_diary_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !diary.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let Some(node) = find_node_for_content("Diary", diary.id).await? else {
        return Ok(error_404());
    };
    if !node.cc_licensed {
        if let Ok(session) = request.session() {
            session.flash("alert", "Impossible de proposer ce journal en dépêche");
        }
        return Ok(Redirect::to(&format!("/users/{raw_user}/journaux/{}/modifier", diary.cached_slug)).into_response());
    }
    let owner = if let Some(oid) = diary.owner_id { User::find(oid).await? } else { None };
    let owner_acc = if let Some(ref o) = owner {
        Account::query().filter(Account::user_id.eq(Some(o.id))).first().await?
    } else {
        None
    };
    let sec_id = Section::default_section().await?.map(|s| s.id).unwrap_or(1);
    let now = Timestamp::now();
    let author_name = owner.as_ref().map(|u| u.display_name().to_string()).unwrap_or_else(|| "Anonyme".to_string());
    let author_email = owner_acc.as_ref().map(|a| a.email.clone()).unwrap_or_else(|| User::COLLECTIVE_EMAIL.to_string());
    let wiki_first = "**TODO** insérer une synthèse du journal";
    let wiki_second = diary.wiki_body.as_deref().unwrap_or("");
    let body_html = pipeline::render_async(wiki_first, &PipelineContext::default()).await;
    let second_html = pipeline::render_async(wiki_second, &PipelineContext::with_toc()).await;
    let slug = unique_slug("news", &slugify(&diary.title)).await;
    let title = &diary.title;

    let news_id = db::query!(
        "INSERT INTO news (state, title, cached_slug, section_id, author_name, author_email, body, second_part, created_at, updated_at, submitted_at) \
         VALUES ('draft', {title}, {slug}, {sec_id}, {author_name}, {author_email}, {body_html}, {second_html}, {now}, {now}, {now})"
    )
    .insert_returning_id()
    .await?
    .unwrap_or(0) as i32;

    let owner_uid = owner.as_ref().map(|u| u.id);
    let interest = Node::compute_interest_value(0, ContentKind::News.interest_coefficient(), now);
    let _ = db::query!(
        "INSERT INTO nodes (content_id, content_type, user_id, public, cc_licensed, score, interest, comments_count, created_at, updated_at) \
         VALUES ({news_id}, 'News', {owner_uid}, 0, 1, 0, {interest}, 0, {now}, {now})"
    )
    .insert()
    .await?;

    let ctx = build_layout_context(&request).await?;
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    let link_url = format!("{}/users/{owner_slug}/journaux/{}", ctx.public_url, diary.cached_slug);
    let lid = db::query!(
        "INSERT INTO links (news_id, title, url, lang, created_at, updated_at) \
         VALUES ({news_id}, 'Journal à l’origine de la dépêche', {link_url}, 'fr', {now}, {now})"
    )
    .insert_returning_id()
    .await?
    .unwrap_or(0) as i32;
    let _ = redis::set(Link::url_redis_key(lid), link_url.as_str()).await;
    let _ = redis::set(format!("convert/{news_id}"), diary.id.to_string()).await;

    if auth.account.is_amr() {
        Ok(Redirect::to(&format!("/redaction/news/{slug}")).into_response())
    } else {
        if let Ok(session) = request.session() {
            session.flash("notice", "Merci d’avoir proposé ce journal en dépêche");
        }
        Ok(Redirect::to("/").into_response())
    }
}

#[derive(Debug, Deserialize, Default)]
struct MovePostFields {
    #[serde(default)]
    forum_id: String,
}

#[derive(Debug, Deserialize, Default)]
struct MoveDiaryForm {
    #[serde(default)]
    post: MovePostFields,
}

pub async fn diaries_move(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(diary) = find_diary_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !diary.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let form: MoveDiaryForm = parse_form_input(&request);
    let Ok(forum_id) = form.post.forum_id.trim().parse::<i32>() else {
        if let Ok(session) = request.session() {
            session.flash("alert", "Impossible de déplacer ce journal. Avez‑vous bien choisi un forum ?");
        }
        return Ok(Redirect::to(&format!("/users/{raw_user}/journaux/{}/modifier", diary.cached_slug)).into_response());
    };
    let Some(forum) = Forum::find(forum_id).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("Diary", diary.id).await? else {
        return Ok(error_404());
    };

    let now = Timestamp::now();
    let slug = unique_slug("posts", &slugify(&diary.title)).await;
    let d_title = &diary.title;
    let d_body = diary.body.as_deref().unwrap_or("");
    let d_wiki = diary.wiki_body.as_deref().unwrap_or("");
    let d_trunc = diary.truncated_body.as_deref().unwrap_or("");
    let fid = forum.id;

    let post_id = db::query!(
        "INSERT INTO posts (forum_id, title, cached_slug, body, wiki_body, truncated_body, created_at, updated_at) \
         VALUES ({fid}, {d_title}, {slug}, {d_body}, {d_wiki}, {d_trunc}, {now}, {now})"
    )
    .insert_returning_id()
    .await?
    .unwrap_or(0) as i32;

    let old_node_id = node.id;
    let _ = db::query!(
        "UPDATE nodes SET content_type = 'Post', content_id = {post_id}, updated_at = {now} WHERE id = {old_node_id}"
    )
    .update()
    .await?;
    let _ = Node::recompute_interest_in_db(old_node_id, ContentKind::Post.interest_coefficient()).await;

    let ctx = build_layout_context(&request).await?;
    let owner = if let Some(oid) = diary.owner_id { User::find(oid).await? } else { None };
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    push_amr_board_notification(&format!(
        "Le journal {}/users/{owner_slug}/journaux/{} a été déplacé vers les forums par {actor_name} {}/users/{actor_slug}",
        ctx.public_url, diary.cached_slug, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "Le journal a bien été déplacé vers les forums");
    }
    Ok(Redirect::to("/journaux").into_response())
}

// =============================================================================
// 6. BookmarksController
// =============================================================================

pub async fn bookmarks_index(request: Request) -> laravel::Result<Response> {
    if request_wants_atom(&request, None) {
        return bookmarks_index_atom(request).await;
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les liens".to_string(), "LinuxFr.org".to_string()];
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, total) = query_public_nodes(&["Bookmark"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build("/liens", page, total, PER_PAGE);
    render_view(
        "bookmarks.index",
        &ctx,
        json!({
            "controller_name": "bookmarks",
            "action_name": "index",
            "current_path": request.path(),
            "order": order,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

pub async fn bookmarks_index_atom(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let (raw_nodes, _) = query_public_nodes(&["Bookmark"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, None, &ctx.public_url).await;
    render_format("bookmarks.index_atom", "application/atom+xml; charset=utf-8", &ctx, json!({ "nodes": nodes }))
}

pub async fn bookmarks_new(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !Bookmark::creatable_by(&auth.account) {
        return not_enough_karma(&ctx, "liens");
    }
    ctx.titles = vec!["Partager un lien".to_string(), "LinuxFr.org".to_string()];
    let langs = load_langs_list().await;
    render_view(
        "bookmarks.new",
        &ctx,
        json!({
            "controller_name": "bookmarks",
            "action_name": "new",
            "current_path": request.path(),
            "bookmark": { "new_record": true, "lang": "fr" },
            "langs": langs,
            "preview_mode": false,
        }),
    )
}

#[derive(Debug, Deserialize, Default)]
struct BookmarkFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    link: String,
    #[serde(default)]
    lang: String,
}

#[derive(Debug, Deserialize, Default)]
struct BookmarkForm {
    #[serde(default)]
    bookmark: BookmarkFieldsInput,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    commit: String,
}

pub async fn bookmarks_create(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !Bookmark::creatable_by(&auth.account) {
        return not_enough_karma(&ctx, "liens");
    }
    let form: BookmarkForm = parse_form_input(&request);
    let preview_mode = form.commit == "Prévisualiser";
    let title = form.bookmark.title.trim().to_string();
    let normalized = UriValidator::before_validation(Some(&form.bookmark.link), None).unwrap_or_default();
    let link = UriValidator::after_validation(Some(&normalized)).unwrap_or(normalized);
    let lang = form.bookmark.lang.trim().to_string();

    let mut errors = Vec::new();
    let mut link_err = false;
    if title.is_empty() {
        errors.push("Le titre est obligatoire".to_string());
    } else if title.chars().count() > Bookmark::MAX_TITLE_LEN {
        errors.push("Le titre est trop long".to_string());
    }
    if link.is_empty() {
        errors.push("Vous ne pouvez pas poster un lien vide".to_string());
        link_err = true;
    } else if !UriValidator::is_valid(&link, Some(&["http", "https"]), "") || link.chars().count() > Bookmark::MAX_LINK_LEN {
        errors.push("Le lien n'est pas valide".to_string());
        link_err = true;
    }
    let valid_langs = valid_lang_codes().await;
    if !valid_langs.contains(&lang) {
        errors.push("La langue du lien doit être définie".to_string());
    }
    if errors.is_empty() {
        let dup_title: i64 = db::query!("SELECT COUNT(*) FROM bookmarks WHERE title = {title}").scalar().await?.unwrap_or(0);
        if dup_title > 0 {
            errors.push("Un lien avec le même titre a déjà été proposé".to_string());
        }
        let dup_link: i64 = db::query!("SELECT COUNT(*) FROM bookmarks WHERE link = {link}").scalar().await?.unwrap_or(0);
        if dup_link > 0 {
            errors.push("Cette adresse de lien a déjà été proposée".to_string());
            link_err = true;
        }
    }

    if !preview_mode && errors.is_empty() {
        let now = Timestamp::now();
        let slug = unique_slug("bookmarks", &slugify(&title)).await;
        let owner_id = auth.account.user_id;
        let bm_id = db::query!(
            "INSERT INTO bookmarks (title, cached_slug, owner_id, link, lang, created_at, updated_at) \
             VALUES ({title}, {slug}, {owner_id}, {link}, {lang}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        let interest = Node::compute_interest_value(0, ContentKind::Bookmark.interest_coefficient(), now);
        let node_id = db::query!(
            "INSERT INTO nodes (content_id, content_type, user_id, public, cc_licensed, score, interest, comments_count, created_at, updated_at) \
             VALUES ({bm_id}, 'Bookmark', {owner_id}, 1, 0, 0, {interest}, 0, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        if !form.tags.trim().is_empty() {
            apply_tags_to_node(node_id, &form.tags, &auth).await;
        }
        let owner_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
        if let Ok(session) = request.session() {
            session.flash("notice", "Votre lien a bien été partagé");
        }
        return Ok(Redirect::to(&format!("/users/{owner_slug}/liens/{slug}")).into_response());
    }

    if link_err {
        ctx.flash.insert("alert".to_string(), "Votre lien est invalide, veuillez le corriger.".to_string());
    }
    ctx.titles = vec!["Partager un lien".to_string(), "LinuxFr.org".to_string()];
    let langs = load_langs_list().await;
    let owner_json = auth.user.as_ref().map(|u| user_to_json(u, &ctx.public_url));
    let preview_tags: Vec<String> = TagList::parse(&form.tags).0;

    render_view(
        "bookmarks.new",
        &ctx,
        json!({
            "controller_name": "bookmarks",
            "action_name": "new",
            "current_path": request.path(),
            "bookmark": {
                "new_record": true,
                "valid": errors.is_empty(),
                "errors": errors,
                "title": title,
                "link": link,
                "lang": lang,
                "owner": owner_json,
                "user": owner_json,
                "node": { "id": 0, "cc_licensed": false, "preview_tags": preview_tags, "score": 0, "comments_count": 0 },
            },
            "langs": langs,
            "tags_param": form.tags,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn bookmarks_show(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(bm) = find_bookmark_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    let owner = if let Some(oid) = bm.owner_id { User::find(oid).await? } else { None };
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    let canonical = format!("/users/{owner_slug}/liens/{}", bm.cached_slug);
    if request.path() != canonical {
        return Ok(Redirect::to(&canonical).permanent().into_response());
    }
    let Some(node) = find_node_for_content("Bookmark", bm.id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    let is_admin = ctx.current_account.as_ref().is_some_and(|a| a.account.is_admin());
    if !node.public && !is_admin {
        return Ok(error_403());
    }
    if !node.public {
        ctx.flash.insert(
            "alert".to_string(),
            "Attention, ce lien a été supprimé et n’est visible que par l’équipe d'administration".to_string(),
        );
    }
    if let Some(ref acc) = ctx.current_account {
        mark_node_read(node.id, acc.account.id).await;
    }
    let mut item = build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, true)
        .await
        .unwrap_or_else(|| json!({ "id": bm.id, "title": bm.title }));
    let content_for_comments = item.get("node").and_then(|n| n.get("content")).cloned().unwrap_or(Value::Null);
    let threads = load_comment_threads_json(node.id, &content_for_comments, ctx.current_account.as_ref(), &ctx.public_url).await?;
    if let Some(m) = item.get_mut("node").and_then(Value::as_object_mut) {
        m.insert("threads".into(), json!(threads));
    }
    ctx.titles = vec![bm.title.clone(), "LinuxFr.org".to_string()];
    let mut resp = render_view(
        "bookmarks.show",
        &ctx,
        json!({
            "controller_name": "bookmarks",
            "action_name": "show",
            "current_path": request.path(),
            "bookmark": item,
        }),
    )?;
    if let Ok(val) = header::HeaderValue::from_str(&format!("<{}{canonical}>; rel=\"canonical\"", ctx.public_url)) {
        resp.headers_mut().insert(header::LINK, val);
    }
    Ok(resp)
}

pub async fn bookmarks_edit(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(bm) = find_bookmark_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !bm.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Éditer un lien".to_string(), "LinuxFr.org".to_string()];
    let owner = if let Some(oid) = bm.owner_id { User::find(oid).await? } else { None };
    let langs = load_langs_list().await;
    render_view(
        "bookmarks.edit",
        &ctx,
        json!({
            "controller_name": "bookmarks",
            "action_name": "edit",
            "current_path": request.path(),
            "bookmark": {
                "id": bm.id,
                "new_record": false,
                "title": bm.title,
                "slug": bm.cached_slug,
                "cached_slug": bm.cached_slug,
                "link": bm.link,
                "lang": bm.lang,
                "owner": owner.as_ref().map(|u| user_to_json(u, &ctx.public_url)),
            },
            "langs": langs,
            "preview_mode": false,
        }),
    )
}

pub async fn bookmarks_update(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(bm) = find_bookmark_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !bm.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let form: BookmarkForm = parse_form_input(&request);
    let preview_mode = form.commit == "Prévisualiser";
    let title = form.bookmark.title.trim().to_string();
    let normalized = UriValidator::before_validation(Some(&form.bookmark.link), None).unwrap_or_default();
    let link = UriValidator::after_validation(Some(&normalized)).unwrap_or(normalized);
    let lang = form.bookmark.lang.trim().to_string();
    let mut errors = Vec::new();
    if title.is_empty() {
        errors.push("Le titre est obligatoire".to_string());
    }
    if !UriValidator::is_valid(&link, Some(&["http", "https"]), "") {
        errors.push("Le lien n'est pas valide".to_string());
    }
    let owner = if let Some(oid) = bm.owner_id { User::find(oid).await? } else { None };
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");

    if !preview_mode && errors.is_empty() {
        let now = Timestamp::now();
        let bid = bm.id;
        db::query!(
            "UPDATE bookmarks SET title = {title}, link = {link}, lang = {lang}, updated_at = {now} WHERE id = {bid}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash("notice", "Le lien a bien été modifié");
        }
        return Ok(Redirect::to(&format!("/users/{owner_slug}/liens/{}", bm.cached_slug)).into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    if !errors.is_empty() {
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce lien".to_string());
    }
    let langs = load_langs_list().await;
    render_view(
        "bookmarks.edit",
        &ctx,
        json!({
            "controller_name": "bookmarks",
            "action_name": "edit",
            "current_path": request.path(),
            "bookmark": {
                "id": bm.id,
                "new_record": false,
                "valid": errors.is_empty(),
                "errors": errors,
                "title": title,
                "slug": bm.cached_slug,
                "cached_slug": bm.cached_slug,
                "link": link,
                "lang": lang,
                "owner": owner.as_ref().map(|u| user_to_json(u, &ctx.public_url)),
            },
            "langs": langs,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn bookmarks_destroy(Params((raw_user, raw_id)): Params<(String, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let user_opt = find_user_by_param(&raw_user).await?;
    let Some(bm) = find_bookmark_by_param(user_opt.as_ref().map(|u| u.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !bm.updatable_by(&auth.account) {
        return Ok(error_403());
    }
    let bid = bm.id;
    db::query!("UPDATE nodes SET public = 0 WHERE content_type = 'Bookmark' AND content_id = {bid}")
        .update()
        .await?;
    let ctx = build_layout_context(&request).await?;
    let owner = if let Some(oid) = bm.owner_id { User::find(oid).await? } else { None };
    let owner_slug = owner.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    push_amr_board_notification(&format!(
        "Le lien {}/users/{owner_slug}/liens/{} a été supprimé par {actor_name} {}/users/{actor_slug}",
        ctx.public_url, bm.cached_slug, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "Le lien a bien été supprimé");
    }
    Ok(Redirect::to("/liens").into_response())
}

// =============================================================================
// 7. CommentsController
// =============================================================================

async fn load_node_content_summary(node: &Node) -> Value {
    let Some(cid) = node.content_id else { return json!({}) };
    let ctype = node.content_type.as_ref().map(|m| m.name()).unwrap_or("");
    let now = Timestamp::now();
    let too_old = node.is_too_old_for_comments(now);
    match ctype {
        "News" => {
            if let Ok(Some(n)) = News::find(cid).await {
                return json!({ "id": n.id, "content_type": "News", "title": n.title, "slug": n.cached_slug, "path": format!("/news/{}", n.cached_slug), "too_old_for_comments": too_old });
            }
        }
        "Diary" => {
            if let Ok(Some(d)) = Diary::find(cid).await {
                let owner_slug = if let Some(oid) = d.owner_id {
                    User::find(oid).await.ok().flatten().map(|u| u.cached_slug).unwrap_or_else(|| "0".to_string())
                } else { "0".to_string() };
                return json!({ "id": d.id, "content_type": "Diary", "title": d.title, "slug": d.cached_slug, "path": format!("/users/{owner_slug}/journaux/{}", d.cached_slug), "too_old_for_comments": too_old });
            }
        }
        "Bookmark" => {
            if let Ok(Some(b)) = Bookmark::find(cid).await {
                let owner_slug = if let Some(oid) = b.owner_id {
                    User::find(oid).await.ok().flatten().map(|u| u.cached_slug).unwrap_or_else(|| "0".to_string())
                } else { "0".to_string() };
                return json!({ "id": b.id, "content_type": "Bookmark", "title": b.title, "slug": b.cached_slug, "path": format!("/users/{owner_slug}/liens/{}", b.cached_slug), "too_old_for_comments": too_old });
            }
        }
        "Post" => {
            if let Ok(Some(p)) = Post::find(cid).await {
                let forum_slug = Forum::find(p.forum_id).await.ok().flatten().map(|f| f.cached_slug).unwrap_or_else(|| "0".to_string());
                return json!({ "id": p.id, "content_type": "Post", "title": p.title, "slug": p.cached_slug, "path": format!("/forums/{forum_slug}/posts/{}", p.cached_slug), "too_old_for_comments": too_old });
            }
        }
        "Poll" => {
            if let Ok(Some(p)) = Poll::find(cid).await {
                return json!({ "id": p.id, "content_type": "Poll", "title": p.title, "slug": p.cached_slug, "path": format!("/sondages/{}", p.cached_slug), "too_old_for_comments": too_old });
            }
        }
        "Tracker" => {
            if let Ok(Some(t)) = Tracker::find(cid).await {
                return json!({ "id": t.id, "content_type": "Tracker", "title": t.title, "slug": t.cached_slug, "path": format!("/suivi/{}", t.cached_slug), "too_old_for_comments": false });
            }
        }
        "WikiPage" => {
            if let Ok(Some(w)) = WikiPage::find(cid).await {
                return json!({ "id": w.id, "content_type": "WikiPage", "title": w.title, "slug": w.cached_slug, "path": format!("/wiki/{}", w.cached_slug), "too_old_for_comments": false });
            }
        }
        _ => {}
    }
    json!({ "id": cid, "content_type": ctype, "title": "", "path": format!("/nodes/{}", node.id), "too_old_for_comments": too_old })
}

async fn node_commentable_by(node: &Node, account: &Account) -> bool {
    let blocked = redis::exists(format!("block/{}", account.id)).await.unwrap_or(false);
    if blocked {
        return false;
    }
    let Some(cid) = node.content_id else { return false };
    let ctype = node.content_type.as_ref().map(|m| m.name()).unwrap_or("");
    let now = Timestamp::now();
    match ctype {
        "News" => {
            let Ok(Some(n)) = News::find(cid).await else { return false };
            n.viewable_by(Some(account)) && !node.is_too_old_for_comments(now) && n.is_published()
        }
        "Diary" | "Post" | "Bookmark" => {
            (node.public || account.is_admin()) && !node.is_too_old_for_comments(now)
        }
        "Poll" => {
            let Ok(Some(p)) = Poll::find(cid).await else { return false };
            p.viewable_by(Some(account)) && !node.is_too_old_for_comments(now)
        }
        "Tracker" | "WikiPage" => node.public || account.is_admin(),
        _ => false,
    }
}

pub async fn comments_index(Params(node_id): Params<i32>, request: Request) -> laravel::Result<Response> {
    comments_index_impl(node_id, request, false).await
}

pub async fn comments_index_atom(Params(node_id): Params<i32>, request: Request) -> laravel::Result<Response> {
    comments_index_impl(node_id, request, true).await
}

async fn comments_index_impl(node_id: i32, request: Request, force_atom: bool) -> laravel::Result<Response> {
    let Some(node) = Node::find(node_id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    let is_atom = force_atom || request_wants_atom(&request, None);
    let content = load_node_content_summary(&node).await;
    let comments = Comment::query()
        .filter(Comment::node_id.eq(node.id) & Comment::state.eq(CommentState::Published))
        .order_by(Comment::id.desc())
        .get()
        .await?;
    let mut comments_json = Vec::with_capacity(comments.len());
    for c in comments {
        comments_json.push(comment_to_json(&c, &content, ctx.current_account.as_ref(), None, false, &ctx.public_url).await);
    }
    let payload = json!({
        "controller_name": "comments",
        "action_name": "index",
        "current_path": request.path(),
        "node": { "id": node.id, "created_at": node.created_at.map(|t| t.to_string()), "content": content },
        "comments": comments_json,
    });
    if is_atom {
        render_format("comments.index_atom", "application/atom+xml; charset=utf-8", &ctx, payload)
    } else {
        ctx.titles = vec!["Les commentaires".to_string(), "LinuxFr.org".to_string()];
        render_view("comments.index", &ctx, payload)
    }
}

pub async fn comments_show(Params((node_id, id)): Params<(i32, i32)>, request: Request) -> laravel::Result<Response> {
    let Some(node) = Node::find(node_id).await? else {
        return Ok(error_404());
    };
    let Some(comment) = Comment::query()
        .filter(Comment::node_id.eq(node.id) & Comment::id.eq(id))
        .first()
        .await?
    else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    if !comment.viewable_by(ctx.current_account.as_ref().map(|a| &a.account)) {
        return Ok(error_403());
    }
    if comment.score < 0 {
        ctx.dont_index = true;
    }
    ctx.titles = vec![comment.title.clone(), "LinuxFr.org".to_string()];
    let content = load_node_content_summary(&node).await;
    let pat = format!("{}%", comment.materialized_path.as_deref().unwrap_or(""));
    let has_children = db::query!(
        "SELECT COUNT(*) FROM comments WHERE node_id = {node_id} AND id != {id} AND materialized_path LIKE {pat}"
    )
    .scalar::<i64>()
    .await?
    .unwrap_or(0)
        > 0;
    let cjson = comment_to_json(&comment, &content, ctx.current_account.as_ref(), None, has_children, &ctx.public_url).await;
    render_view(
        "comments.show",
        &ctx,
        json!({
            "controller_name": "comments",
            "action_name": "show",
            "current_path": request.path(),
            "comment": cjson,
        }),
    )
}

pub async fn comments_new(Params(node_id): Params<i32>, request: Request) -> laravel::Result<Response> {
    comments_new_or_answer(node_id, None, request).await
}

pub async fn comments_answer(Params((node_id, id)): Params<(i32, i32)>, request: Request) -> laravel::Result<Response> {
    comments_new_or_answer(node_id, Some(id), request).await
}

async fn comments_new_or_answer(node_id: i32, parent_id: Option<i32>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else {
        return Ok(error_404());
    };
    let content = load_node_content_summary(&node).await;
    if !node_commentable_by(&node, &auth.account).await {
        let blocked = redis::exists(format!("block/{}", auth.account.id)).await.unwrap_or(false);
        if let Ok(session) = request.session() {
            let msg = if blocked {
                "L’équipe de modération a temporairement bloqué vos commentaires sur le site"
            } else {
                "Impossible de commenter un contenu datant de plus de trois mois"
            };
            session.flash("alert", msg);
        }
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        return Ok(Redirect::to(target).into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Écrire un commentaire".to_string(), "LinuxFr.org".to_string()];

    let (parent_json, default_title) = if let Some(pid) = parent_id {
        if let Some(p) = Comment::query()
            .filter(Comment::node_id.eq(node.id) & Comment::id.eq(pid))
            .first()
            .await?
        {
            if !p.is_deleted() {
                let pjson = comment_to_json(&p, &content, Some(&auth), None, false, &ctx.public_url).await;
                let reply_t = Comment::reply_title(&p.title);
                (Some(pjson), reply_t)
            } else {
                (None, String::new())
            }
        } else {
            (None, String::new())
        }
    } else {
        (None, String::new())
    };

    let item = build_render_item(&node, Some(&auth), &ctx.public_url, false).await;
    render_view(
        "comments.new",
        &ctx,
        json!({
            "controller_name": "comments",
            "action_name": "new",
            "current_path": request.path(),
            "node": { "id": node.id, "content": item.unwrap_or_else(|| content.clone()) },
            "comment": {
                "title": default_title,
                "parent_id": parent_id,
                "parent": parent_json,
                "content": content,
                "node": { "id": node.id, "content": content },
            },
            "preview_mode": false,
        }),
    )
}

#[derive(Debug, Deserialize, Default)]
struct CommentFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    wiki_body: String,
    #[serde(default)]
    parent_id: String,
}

#[derive(Debug, Deserialize, Default)]
struct CommentForm {
    #[serde(default)]
    comment: CommentFieldsInput,
    #[serde(default)]
    commit: String,
}

pub async fn comments_create(Params(node_id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else {
        return Ok(error_404());
    };
    if !node_commentable_by(&node, &auth.account).await {
        return Ok(error_403());
    }
    let form: CommentForm = parse_form_input(&request);
    let preview_mode = form.commit == "Prévisualiser";
    let title = form.comment.title.trim().to_string();
    let wiki_body = form.comment.wiki_body.clone();
    let parent_id: Option<i32> = form.comment.parent_id.trim().parse().ok();

    let mut errors = Vec::new();
    if title.is_empty() {
        errors.push("Le titre est obligatoire".to_string());
    } else if title.chars().count() > Comment::MAX_TITLE_LEN {
        errors.push("Le titre est trop long".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("Vous ne pouvez pas poster un commentaire vide".to_string());
    }

    let nofollow = auth.account.karma < 50;
    let body_html = pipeline::render_async(&wiki_body, &PipelineContext::for_comment(nofollow)).await;
    let content = load_node_content_summary(&node).await;

    if !preview_mode && errors.is_empty() {
        let now = Timestamp::now();
        let is_post = node.content_kind() == Some(ContentKind::Post);
        let default_score = Comment::default_score(auth.account.karma, is_post);
        let uid = auth.account.user_id;

        let parent = if let Some(pid) = parent_id {
            Comment::query().filter(Comment::node_id.eq(node.id) & Comment::id.eq(pid)).first().await?
        } else {
            None
        };
        let parent_path = parent.as_ref().and_then(|p| p.materialized_path.as_deref());

        let cid = db::query!(
            "INSERT INTO comments (node_id, user_id, state, title, score, answered_to_self, body, wiki_body, created_at, updated_at) \
             VALUES ({node_id}, {uid}, 'published', {title}, {default_score}, 0, {body_html}, {wiki_body}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        let mat_path = Comment::build_materialized_path(parent_path, cid);
        let answered_to_self = if let Some(u) = uid {
            if parent.is_some() {
                db::query!(
                    "SELECT COUNT(*) FROM comments WHERE node_id = {node_id} AND user_id = {u} \
                     AND LOCATE(materialized_path, {mat_path}) > 0 AND id != {cid}"
                )
                .scalar::<i64>()
                .await?
                .unwrap_or(0)
                    > 0
            } else {
                false
            }
        } else {
            false
        };

        db::query!(
            "UPDATE comments SET materialized_path = {mat_path}, answered_to_self = {answered_to_self} WHERE id = {cid}"
        )
        .update()
        .await?;

        db::query!(
            "UPDATE nodes SET comments_count = comments_count + 1, last_commented_at = {now} WHERE id = {node_id}"
        )
        .update()
        .await?;

        // Notify parent authors and node owner via Redis dashboard/{account_id}
        if let Ok(mut conn) = redis::default_connection() {
            let parent_rows = db::query!(
                "SELECT DISTINCT user_id FROM comments WHERE node_id = {node_id} AND LOCATE(materialized_path, {mat_path}) = 1 AND id != {cid}"
            )
            .select()
            .await
            .unwrap_or_default();
            for row in parent_rows {
                if let Ok(Some(puid)) = row.try_get::<Option<i32>>("user_id") {
                    if Some(puid) != uid {
                        if let Ok(Some(pacc)) = Account::query().filter(Account::user_id.eq(Some(puid))).first().await {
                            let dkey = format!("dashboard/{}", pacc.id);
                            let _: Result<usize, _> = conn.sadd(&dkey, node_id.to_string()).await;
                            let _: Result<bool, _> = conn.expire(&dkey, 86400 * 7).await;
                        }
                    }
                }
            }
            if node.user_id != uid {
                if let Some(nuid) = node.user_id {
                    if let Ok(Some(nacc)) = Account::query().filter(Account::user_id.eq(Some(nuid))).first().await {
                        let dkey = format!("dashboard/{}", nacc.id);
                        let _: Result<usize, _> = conn.sadd(&dkey, node_id.to_string()).await;
                        let _: Result<bool, _> = conn.expire(&dkey, 86400 * 7).await;
                    }
                }
            }
            // Comment stats counters
            let today = laravel::time::today();
            let ctype = node.content_type.as_ref().map(|m| m.name()).unwrap_or("");
            let ykey = format!("{}{}/{ctype}", crate::models::CommentsStats::REDIS_YEAR_PREFIX, today.year());
            let mkey = format!("{}{:04}{:02}/{ctype}", crate::models::CommentsStats::REDIS_MONTH_PREFIX, today.year(), today.month() as u8);
            let wday = (today.weekday().to_sunday_zero_offset() - 1).rem_euclid(7);
            let wkey = format!("{}{wday}", crate::models::CommentsStats::REDIS_WDAY_PREFIX);
            let _: Result<isize, _> = conn.incr(&ykey, 1).await;
            let _: Result<isize, _> = conn.incr(&mkey, 1).await;
            let _: Result<isize, _> = conn.incr(&wkey, 1).await;
        }

        if let Ok(session) = request.session() {
            session.flash("notice", "Votre commentaire a bien été posté");
        }
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        return Ok(Redirect::to(&format!("{target}#comment-{cid}")).into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Écrire un commentaire".to_string(), "LinuxFr.org".to_string()];
    let parent_json = if let Some(pid) = parent_id {
        if let Some(p) = Comment::query().filter(Comment::node_id.eq(node.id) & Comment::id.eq(pid)).first().await? {
            Some(comment_to_json(&p, &content, Some(&auth), None, false, &ctx.public_url).await)
        } else {
            None
        }
    } else {
        None
    };
    let item = build_render_item(&node, Some(&auth), &ctx.public_url, false).await;
    let user_json = auth.user.as_ref().map(|u| user_to_json(u, &ctx.public_url));

    render_view(
        "comments.new",
        &ctx,
        json!({
            "controller_name": "comments",
            "action_name": "new",
            "current_path": request.path(),
            "node": { "id": node.id, "content": item.unwrap_or_else(|| content.clone()) },
            "comment": {
                "valid": errors.is_empty(),
                "errors": errors,
                "title": title,
                "wiki_body": wiki_body,
                "body": body_html,
                "parent_id": parent_id,
                "parent": parent_json,
                "user": user_json,
                "content": content,
                "node": { "id": node.id, "content": content },
            },
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn comments_edit(Params((node_id, id)): Params<(i32, i32)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(comment) = Comment::query()
        .filter(Comment::node_id.eq(node_id) & Comment::id.eq(id))
        .first()
        .await?
    else {
        return Ok(error_404());
    };
    let pat = format!("{}%", comment.materialized_path.as_deref().unwrap_or(""));
    let has_children = db::query!(
        "SELECT COUNT(*) FROM comments WHERE node_id = {node_id} AND id != {id} AND materialized_path LIKE {pat}"
    )
    .scalar::<i64>()
    .await?
    .unwrap_or(0)
        > 0;
    let ctx = build_layout_context(&request).await?;
    if !comment.updatable_by(&auth.account, has_children, Timestamp::now()) {
        return too_old_for_edition(&ctx, "commentaire", Comment::EDITION_PERIOD_IN_MINUTES);
    }
    let Some(node) = Node::find(node_id).await? else { return Ok(error_404()) };
    let content = load_node_content_summary(&node).await;
    let cjson = comment_to_json(&comment, &content, Some(&auth), None, has_children, &ctx.public_url).await;
    render_view(
        "comments.edit",
        &ctx,
        json!({
            "controller_name": "comments",
            "action_name": "edit",
            "current_path": request.path(),
            "comment": cjson,
            "preview_mode": false,
        }),
    )
}

pub async fn comments_update(Params((node_id, id)): Params<(i32, i32)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else { return Ok(error_404()) };
    let Some(comment) = Comment::query()
        .filter(Comment::node_id.eq(node.id) & Comment::id.eq(id))
        .first()
        .await?
    else {
        return Ok(error_404());
    };
    let pat = format!("{}%", comment.materialized_path.as_deref().unwrap_or(""));
    let has_children = db::query!(
        "SELECT COUNT(*) FROM comments WHERE node_id = {node_id} AND id != {id} AND materialized_path LIKE {pat}"
    )
    .scalar::<i64>()
    .await?
    .unwrap_or(0)
        > 0;
    if !comment.updatable_by(&auth.account, has_children, Timestamp::now()) {
        return Ok(error_403());
    }
    let form: CommentForm = parse_form_input(&request);
    let preview_mode = form.commit == "Prévisualiser";
    let title = form.comment.title.trim().to_string();
    let wiki_body = form.comment.wiki_body.clone();
    let mut errors = Vec::new();
    if title.is_empty() {
        errors.push("Le titre est obligatoire".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("Vous ne pouvez pas poster un commentaire vide".to_string());
    }
    let body_html = pipeline::render_async(&wiki_body, &PipelineContext::for_comment(auth.account.karma < 50)).await;
    let content = load_node_content_summary(&node).await;

    if !preview_mode && errors.is_empty() {
        let now = Timestamp::now();
        db::query!(
            "UPDATE comments SET title = {title}, body = {body_html}, wiki_body = {wiki_body}, updated_at = {now} WHERE id = {id}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash("notice", "Votre commentaire a bien été modifié");
        }
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        return Ok(Redirect::to(&format!("{target}#comment-{id}")).into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    if !errors.is_empty() {
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce commentaire".to_string());
    }
    let mut cjson = comment_to_json(&comment, &content, Some(&auth), None, has_children, &ctx.public_url).await;
    if let Some(m) = cjson.as_object_mut() {
        m.insert("title".into(), json!(title));
        m.insert("wiki_body".into(), json!(wiki_body));
        m.insert("body".into(), json!(body_html));
        m.insert("valid".into(), json!(errors.is_empty()));
        m.insert("errors".into(), json!(errors));
    }
    render_view(
        "comments.edit",
        &ctx,
        json!({
            "controller_name": "comments",
            "action_name": "edit",
            "current_path": request.path(),
            "comment": cjson,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn comments_destroy(Params((node_id, id)): Params<(i32, i32)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else { return Ok(error_404()) };
    let Some(comment) = Comment::query()
        .filter(Comment::node_id.eq(node.id) & Comment::id.eq(id))
        .first()
        .await?
    else {
        return Ok(error_404());
    };
    if !comment.destroyable_by(&auth.account) {
        return Ok(error_403());
    }
    let now = Timestamp::now();
    db::query!("UPDATE comments SET state = 'deleted', updated_at = {now} WHERE id = {id}")
        .update()
        .await?;
    let ctx = build_layout_context(&request).await?;
    let content = load_node_content_summary(&node).await;
    let cpath = content.get("path").and_then(Value::as_str).unwrap_or("/");
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    push_amr_board_notification(&format!(
        "Le commentaire {}{cpath}#comment-{id} a été masqué par {actor_name} {}/users/{actor_slug}",
        ctx.public_url, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "Votre commentaire a bien été supprimé");
    }
    Ok(Redirect::to(cpath).into_response())
}

pub async fn comments_templeet(Params(raw): Params<String>) -> laravel::Result<Response> {
    let stripped = raw.strip_suffix(".html").unwrap_or(&raw);
    let id_str = stripped.split(',').next().unwrap_or(stripped);
    let Ok(cid) = id_str.parse::<i32>() else {
        return Ok(error_404());
    };
    let Some(comment) = Comment::find(cid).await? else {
        return Ok(error_404());
    };
    Ok(Redirect::to(&format!("/nodes/{}/comments/{}", comment.node_id, comment.id))
        .permanent()
        .into_response())
}

// =============================================================================
// 8. VotesController & RelevancesController & ReadingsController
// =============================================================================

async fn handle_node_vote(node_id: i32, vote_val: i32, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else {
        return Ok(error_404());
    };
    let content = load_node_content_summary(&node).await;
    let mut nb_votes = auth.account.nb_votes;
    let already_voted = redis::exists(Node::vote_redis_key(node.id, auth.account.id))
        .await
        .unwrap_or(false);

    let can_vote = if node.content_kind() == Some(ContentKind::News) {
        let is_cand = News::find(node.content_id.unwrap_or(0))
            .await
            .ok()
            .flatten()
            .is_some_and(|n| n.is_candidate());
        node.is_votable_by(&auth.account, already_voted)
            || (auth.account.is_amr() && is_cand && node.user_id != auth.account.user_id)
    } else {
        node.is_votable_by(&auth.account, already_voted)
    };

    let notice = if can_vote {
        let key = Node::vote_redis_key(node.id, auth.account.id);
        let prev: Option<String> = if let Ok(mut conn) = redis::default_connection() {
            conn.getset(&key, vote_val.to_string()).await.ok().flatten()
        } else {
            None
        };
        let prev_val = prev.as_deref().and_then(|s| s.parse::<i32>().ok());
        if prev_val != Some(vote_val) {
            let delta = if prev_val.is_some() { vote_val * 2 } else { vote_val };
            if let Ok(mut conn) = redis::default_connection() {
                let _: Result<bool, _> = conn.expire(&key, Node::VOTE_TTL_SECONDS as i64).await;
                if let Some(uid) = node.user_id {
                    let _: Result<isize, _> = conn.incr(format!("users/{uid}/diff_karma"), delta).await;
                }
            }
            if !auth.account.is_amr() {
                let aid = auth.account.id;
                let _ = db::query!("UPDATE accounts SET nb_votes = nb_votes - 1 WHERE id = {aid}")
                    .update()
                    .await;
                nb_votes = (nb_votes - 1).max(0);
            }
            let _ = db::query!("UPDATE nodes SET score = score + {delta} WHERE id = {node_id}")
                .update()
                .await;
            let coeff = node.content_kind().map(ContentKind::interest_coefficient).unwrap_or(2);
            let _ = Node::recompute_interest_in_db(node_id, coeff).await;

            // Candidate news moderator vote tracking
            if node.content_kind() == Some(ContentKind::News) {
                if let Some(news) = News::find(node.content_id.unwrap_or(0)).await? {
                    if news.is_candidate() {
                        if let Ok(mut conn) = redis::default_connection() {
                            let word = if delta > 0 { "pour" } else { "contre" };
                            let who = &auth.account.login;
                            let nid = news.id;
                            if delta.abs() == 2 {
                                let _: Result<usize, _> = conn.srem(format!("news/{nid}/pour"), who).await;
                                let _: Result<usize, _> = conn.srem(format!("news/{nid}/contre"), who).await;
                            } else {
                                let _: Result<isize, _> = conn.incr(format!("users/{who}/nb_votes"), 1).await;
                                let yday = laravel::time::today().day_of_year();
                                let k = format!("users/{who}/nb_votes/{yday}");
                                let _: Result<isize, _> = conn.incr(&k, 1).await;
                                let _: Result<bool, _> = conn.expire(&k, 2_678_400).await;
                            }
                            let _: Result<usize, _> = conn.sadd(format!("news/{nid}/{word}"), who).await;
                        }
                    }
                }
            }
        }
        "Merci pour votre vote"
    } else {
        "Vote impossible"
    };

    if wants_json(&request) {
        Ok(Json(json!({ "notice": notice, "nb_votes": nb_votes })).into_response())
    } else {
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        Ok(Redirect::to(target).into_response())
    }
}

pub async fn votes_for(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    handle_node_vote(id, 1, request).await
}

pub async fn votes_against(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    handle_node_vote(id, -1, request).await
}

async fn handle_comment_vote(id: i32, for_vote: bool, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(comment) = Comment::find(id).await? else {
        return Ok(error_404());
    };
    let mut nb_votes = auth.account.nb_votes;
    let what = if for_vote { "for" } else { "against" };
    let k_for = format!("comments/{}/votes/for", comment.id);
    let k_against = format!("comments/{}/votes/against", comment.id);
    let already_voted = if let Ok(mut conn) = redis::default_connection() {
        let aid = auth.account.id.to_string();
        conn.sismember(&k_for, &aid).await.unwrap_or(false)
            || conn.sismember(&k_against, &aid).await.unwrap_or(false)
    } else {
        false
    };

    let notice = if comment.votable_by(&auth.account, already_voted, Timestamp::now()) {
        let value = if for_vote { 1i32 } else { -1i32 };
        let key = format!("comments/{}/votes/{what}", comment.id);
        let added = if let Ok(mut conn) = redis::default_connection() {
            let res: usize = conn.sadd(&key, auth.account.id.to_string()).await.unwrap_or(0);
            let _: Result<bool, _> = conn.expire(&key, Comment::VOTE_TTL_SECONDS as i64).await;
            if res > 0 && comment.score * (comment.score + value) <= 100 {
                if let Some(uid) = comment.user_id {
                    let _: Result<isize, _> = conn.incr(format!("users/{uid}/diff_karma"), value).await;
                }
            }
            res > 0
        } else {
            false
        };
        if added {
            let aid = auth.account.id;
            let _ = db::query!("UPDATE accounts SET nb_votes = nb_votes - 1 WHERE id = {aid}")
                .update()
                .await;
            nb_votes = (nb_votes - 1).max(0);
            let _ = db::query!("UPDATE comments SET score = score + {value} WHERE id = {id}")
                .update()
                .await;
        }
        "Merci pour votre vote"
    } else {
        "Vote impossible"
    };

    if wants_json(&request) {
        Ok(Json(json!({ "notice": notice, "nb_votes": nb_votes })).into_response())
    } else {
        Ok(redirect_back(&request, "/").into_response())
    }
}

pub async fn relevances_for(Params((_node_id, id)): Params<(i32, i32)>, request: Request) -> laravel::Result<Response> {
    handle_comment_vote(id, true, request).await
}

pub async fn relevances_against(Params((_node_id, id)): Params<(i32, i32)>, request: Request) -> laravel::Result<Response> {
    handle_comment_vote(id, false, request).await
}

pub async fn readings_index(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Les derniers contenus que j’ai lus".to_string(), "LinuxFr.org".to_string()];
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "last_commented_at",
    };

    let pattern = format!("readings/*/{}", auth.account.id);
    let keys: Vec<String> = if let Ok(mut conn) = redis::default_connection() {
        conn.keys(&pattern).await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let ids: Vec<i32> = keys
        .iter()
        .filter_map(|k| k.split('/').nth(1)?.parse::<i32>().ok())
        .collect();

    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let limit = PER_PAGE as u64;

    let (raw_nodes, total) = if ids.is_empty() {
        (Vec::new(), 0)
    } else {
        let total: i64 = db::query!("SELECT COUNT(*) FROM nodes WHERE public = 1 AND id IN ({...ids})")
            .scalar()
            .await?
            .unwrap_or(0);
        let rows = match order {
            "created_at" => db::query!("SELECT * FROM nodes WHERE public = 1 AND id IN ({...ids}) ORDER BY created_at DESC LIMIT {limit} OFFSET {offset}").select_as::<Node>().await?,
            "score" => db::query!("SELECT * FROM nodes WHERE public = 1 AND id IN ({...ids}) ORDER BY score DESC LIMIT {limit} OFFSET {offset}").select_as::<Node>().await?,
            "interest" => db::query!("SELECT * FROM nodes WHERE public = 1 AND id IN ({...ids}) ORDER BY interest DESC LIMIT {limit} OFFSET {offset}").select_as::<Node>().await?,
            "comments_count" => db::query!("SELECT * FROM nodes WHERE public = 1 AND id IN ({...ids}) ORDER BY comments_count DESC LIMIT {limit} OFFSET {offset}").select_as::<Node>().await?,
            _ => db::query!("SELECT * FROM nodes WHERE public = 1 AND id IN ({...ids}) ORDER BY last_commented_at DESC LIMIT {limit} OFFSET {offset}").select_as::<Node>().await?,
        };
        (rows, total)
    };
    let nodes = hydrate_nodes_for_view(&raw_nodes, Some(&auth), &ctx.public_url).await;
    let pagination = PaginationData::build("/readings", page, total, PER_PAGE);
    render_view(
        "readings.index",
        &ctx,
        json!({
            "controller_name": "readings",
            "action_name": "index",
            "current_path": request.path(),
            "order": order,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

pub async fn readings_destroy(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(id).await? else {
        return Ok(error_404());
    };
    if !node.public && !auth.account.is_admin() {
        return Ok(error_403());
    }
    let _ = redis::del(Node::reading_redis_key(node.id, auth.account.id)).await;
    if wants_json(&request) {
        Ok(Json(json!({ "notice": "Ce contenu n’est plus marqué comme lu" })).into_response())
    } else {
        let content = load_node_content_summary(&node).await;
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        Ok(Redirect::to(target).into_response())
    }
}

pub async fn readings_destroy_all(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    if let Ok(mut conn) = redis::default_connection() {
        let keys: Vec<String> = conn.keys(format!("readings/*/{}", auth.account.id)).await.unwrap_or_default();
        if !keys.is_empty() {
            let _: Result<usize, _> = conn.del(keys).await;
        }
    }
    Ok(Redirect::to("/readings").into_response())
}

// =============================================================================
// 9. TagsController
// =============================================================================

pub(crate) async fn apply_tags_to_node(node_id: i32, raw_tags: &str, auth: &AuthenticatedAccount) {
    let list = TagList::parse(raw_tags);
    if list.0.is_empty() {
        return;
    }
    let uid = auth.account.user_id;
    let now = Timestamp::now();
    for tagname in list.0 {
        let existing = Tag::query().filter(Tag::name.eq(&tagname)).first().await.ok().flatten();
        let tag_id = if let Some(t) = existing {
            t.id
        } else {
            let tid = db::query!(
                "INSERT INTO tags (name, taggings_count, public) VALUES ({tagname}, 0, 1)"
            )
            .insert_returning_id()
            .await
            .ok()
            .flatten()
            .unwrap_or(0) as i32;
            if let Some(ref u) = auth.user {
                push_amr_board_notification(&format!(
                    "L’étiquette {tagname} https://linuxfr.org/tags/{tagname}/public vient d’être créée par {} https://linuxfr.org/users/{}",
                    u.display_name(),
                    u.cached_slug
                ))
                .await;
            }
            tid
        };
        if tag_id > 0 {
            let inserted = db::query!(
                "INSERT INTO taggings (tag_id, node_id, user_id, created_at) VALUES ({tag_id}, {node_id}, {uid}, {now})"
            )
            .insert()
            .await
            .is_ok();
            if inserted {
                let _ = db::query!("UPDATE tags SET taggings_count = taggings_count + 1 WHERE id = {tag_id}")
                    .update()
                    .await;
            }
        }
    }
}

pub async fn tags_new(Params(node_id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else { return Ok(error_404()) };
    if !node.public && !auth.account.is_amr() && !auth.account.is_editor() && node.user_id != auth.account.user_id {
        return Ok(error_403());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Étiqueter un contenu".to_string(), "LinuxFr.org".to_string()];
    let tpl = if request.ajax() { "tags._form" } else { "tags.new" };
    render_view(
        tpl,
        &ctx,
        json!({
            "controller_name": "tags",
            "action_name": "new",
            "current_path": request.path(),
            "node": { "id": node.id },
        }),
    )
}

#[derive(Debug, Deserialize, Default)]
struct TagsCreateForm {
    #[serde(default)]
    tags: String,
}

pub async fn tags_create(Params(node_id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else { return Ok(error_404()) };
    if !node.public && !auth.account.is_amr() && !auth.account.is_editor() && node.user_id != auth.account.user_id {
        return Ok(error_403());
    }
    let form: TagsCreateForm = parse_form_input(&request);
    apply_tags_to_node(node.id, &form.tags, &auth).await;
    if request.ajax() {
        let ctx = build_layout_context(&request).await?;
        render_view("tags._link", &ctx, json!({ "node": { "id": node.id } }))
    } else {
        let content = load_node_content_summary(&node).await;
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        Ok(Redirect::to(target).into_response())
    }
}

pub async fn tags_update(Params((node_id, raw_tag)): Params<(i32, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else { return Ok(error_404()) };
    let Some(tag) = Tag::query().filter(Tag::name.eq(&raw_tag)).first().await? else {
        return Ok(error_404());
    };
    let uid = auth.account.user_id;
    let tid = tag.id;
    let now = Timestamp::now();
    let _ = db::query!(
        "INSERT INTO taggings (tag_id, node_id, user_id, created_at) VALUES ({tid}, {node_id}, {uid}, {now})"
    )
    .insert()
    .await;
    let _ = db::query!("UPDATE tags SET taggings_count = taggings_count + 1 WHERE id = {tid}")
        .update()
        .await;

    if wants_json(&request) {
        Ok(Json(json!({ "notice": "Étiquette ajoutée" })).into_response())
    } else {
        let content = load_node_content_summary(&node).await;
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        Ok(Redirect::to(target).into_response())
    }
}

pub async fn tags_destroy(Params((node_id, raw_tag)): Params<(i32, String)>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(node) = Node::find(node_id).await? else { return Ok(error_404()) };
    if let Some(tag) = Tag::query().filter(Tag::name.eq(&raw_tag)).first().await? {
        let tid = tag.id;
        let uid = auth.account.user_id;
        let deleted = db::query!(
            "DELETE FROM taggings WHERE node_id = {node_id} AND tag_id = {tid} AND user_id = {uid}"
        )
        .delete()
        .await
        .unwrap_or(0);
        if deleted > 0 {
            let _ = db::query!(
                "UPDATE tags SET taggings_count = GREATEST(taggings_count - {deleted}, 0) WHERE id = {tid}"
            )
            .update()
            .await;
        }
    }
    if wants_json(&request) {
        Ok(Json(json!({ "notice": "Étiquette enlevée" })).into_response())
    } else {
        let content = load_node_content_summary(&node).await;
        let target = content.get("path").and_then(Value::as_str).unwrap_or("/");
        Ok(Redirect::to(target).into_response())
    }
}

pub async fn tags_autocomplete(request: Request) -> laravel::Result<Response> {
    let _auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let q = query_param(&request, "q").unwrap_or_default();
    let limit = query_param(&request, "limit")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(10);
    let tags = Tag::autocomplete(&q, limit).await.unwrap_or_default();
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        tags.join("\n"),
    )
        .into_response())
}

async fn user_tags_list(uid: i32) -> Vec<Value> {
    let rows = db::query!(
        "SELECT DISTINCT tags.id, tags.name, tags.public FROM tags \
         INNER JOIN taggings ON taggings.tag_id = tags.id \
         WHERE taggings.user_id = {uid} ORDER BY tags.name ASC"
    )
    .select()
    .await
    .unwrap_or_default();
    rows.into_iter()
        .filter_map(|r| {
            let id: i32 = r.try_get("id").ok()?;
            let name: String = r.try_get("name").ok()?;
            let public: bool = r.try_get("public").unwrap_or(true);
            Some(json!({ "id": id, "name": name, "slug": name, "public": public }))
        })
        .collect()
}

pub async fn tags_index(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Tous les contenus que j’ai étiquetés".to_string(), "LinuxFr.org".to_string()];
    let default_order = if auth.account.has_preference(AccountPreferences::SORT_BY_DATE_ON_HOME) {
        "taggings.created_at"
    } else {
        "interest"
    };
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => default_order,
    };
    let uid = auth.account.user_id.unwrap_or(0);
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let limit = PER_PAGE as u64;
    let total: i64 = db::query!(
        "SELECT COUNT(DISTINCT nodes.id) FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
         WHERE nodes.public = 1 AND taggings.user_id = {uid}"
    )
    .scalar()
    .await?
    .unwrap_or(0);

    let raw_nodes = match order {
        "created_at" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} GROUP BY nodes.id ORDER BY nodes.created_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "score" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} GROUP BY nodes.id ORDER BY nodes.score DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "last_commented_at" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} GROUP BY nodes.id ORDER BY nodes.last_commented_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "taggings.created_at" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} GROUP BY nodes.id ORDER BY MAX(taggings.created_at) DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        _ => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} GROUP BY nodes.id ORDER BY nodes.interest DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
    };
    let nodes = hydrate_nodes_for_view(&raw_nodes, Some(&auth), &ctx.public_url).await;
    let tags = user_tags_list(uid).await;
    let pagination = PaginationData::build("/tags", page, total, PER_PAGE);
    render_view(
        "tags.index",
        &ctx,
        json!({
            "controller_name": "tags",
            "action_name": "index",
            "current_path": request.path(),
            "order": order,
            "nodes": nodes,
            "tags": tags,
            "pagination": pagination,
        }),
    )
}

pub async fn tags_show(Params(raw_tag): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    let Some(tag) = Tag::query().filter(Tag::name.eq(&raw_tag)).first().await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![format!("Tous les contenus que j’ai étiquetés avec « {} »", tag.name), "LinuxFr.org".to_string()];
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "interest",
    };
    let uid = auth.account.user_id.unwrap_or(0);
    let tid = tag.id;
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let limit = PER_PAGE as u64;
    let total: i64 = db::query!(
        "SELECT COUNT(DISTINCT nodes.id) FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
         WHERE nodes.public = 1 AND taggings.user_id = {uid} AND taggings.tag_id = {tid}"
    )
    .scalar()
    .await?
    .unwrap_or(0);
    let raw_nodes = match order {
        "created_at" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.created_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "score" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.score DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "last_commented_at" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.last_commented_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        _ => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.user_id = {uid} AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.interest DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
    };
    let nodes = hydrate_nodes_for_view(&raw_nodes, Some(&auth), &ctx.public_url).await;
    let near_tags = tag.near_tags().await.unwrap_or_default();
    let tags = user_tags_list(uid).await;
    let pagination = PaginationData::build(&format!("/tags/{}", tag.name), page, total, PER_PAGE);

    render_view(
        "tags.show",
        &ctx,
        json!({
            "controller_name": "tags",
            "action_name": "show",
            "current_path": request.path(),
            "order": order,
            "tag": { "id": tag.id, "name": tag.name, "slug": tag.name, "public": tag.public, "near_tags": near_tags, "can_update": auth.account.is_amr() },
            "tags": tags,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

pub async fn tags_public(Params(raw_tag): Params<String>, request: Request) -> laravel::Result<Response> {
    tags_public_impl(raw_tag, request, false).await
}

pub async fn tags_public_atom(Params(raw_tag): Params<String>, request: Request) -> laravel::Result<Response> {
    tags_public_impl(raw_tag, request, true).await
}

async fn tags_public_impl(raw_tag: String, request: Request, force_atom: bool) -> laravel::Result<Response> {
    let Some(tag) = Tag::query().filter(Tag::name.eq(&raw_tag)).first().await? else {
        return Ok(error_404());
    };
    let is_atom = force_atom || request_wants_atom(&request, None);
    let mut ctx = build_layout_context(&request).await?;
    if !tag.public {
        ctx.dont_index = true;
    }
    let order_param = query_param(&request, "order");
    let order = match order_param.as_deref() {
        Some(o) if VALID_ORDERS.contains(&o) => o,
        _ => "created_at",
    };
    let tid = tag.id;
    let page = page_param(&request);
    let offset = u64::try_from((page - 1) * PER_PAGE).unwrap_or(0);
    let limit = PER_PAGE as u64;
    let total: i64 = db::query!(
        "SELECT COUNT(DISTINCT nodes.id) FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
         WHERE nodes.public = 1 AND taggings.tag_id = {tid}"
    )
    .scalar()
    .await?
    .unwrap_or(0);
    let raw_nodes = match order {
        "score" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.score DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "interest" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.interest DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        "last_commented_at" => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.last_commented_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        _ => db::query!(
            "SELECT nodes.* FROM nodes INNER JOIN taggings ON taggings.node_id = nodes.id \
             WHERE nodes.public = 1 AND taggings.tag_id = {tid} GROUP BY nodes.id ORDER BY nodes.created_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
    };
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let near_tags = tag.near_tags().await.unwrap_or_default();
    let pagination = PaginationData::build(&format!("/tags/{}/public", tag.name), page, total, PER_PAGE);
    let can_update = ctx.current_account.as_ref().is_some_and(|a| a.account.is_amr());

    let payload = json!({
        "controller_name": "tags",
        "action_name": "public",
        "current_path": request.path(),
        "order": order,
        "tag": { "id": tag.id, "name": tag.name, "slug": tag.name, "public": tag.public, "near_tags": near_tags, "can_update": can_update },
        "nodes": nodes,
        "pagination": pagination,
    });
    if is_atom {
        render_format("tags.public_atom", "application/atom+xml; charset=utf-8", &ctx, payload)
    } else {
        ctx.titles = vec![format!("Tous les contenus étiquetés avec « {} »", tag.name), "LinuxFr.org".to_string()];
        render_view("tags.public", &ctx, payload)
    }
}

pub async fn tags_hide(Params(raw_tag): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(r) => return Ok(r.into_response()),
    };
    if !auth.account.is_amr() {
        return Ok(error_403());
    }
    let Some(tag) = Tag::query().filter(Tag::name.eq(&raw_tag)).first().await? else {
        return Ok(Redirect::to("/").into_response());
    };
    let new_public = !tag.public;
    let tid = tag.id;
    db::query!("UPDATE tags SET public = {new_public} WHERE id = {tid}")
        .update()
        .await?;
    let ctx = build_layout_context(&request).await?;
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    let state_word = if new_public { "visible" } else { "cachée" };
    push_amr_board_notification(&format!(
        "L’étiquette {} {}/tags/{}/public est désormais {state_word}, modifiée par {actor_name} {}/users/{actor_slug}",
        tag.name, ctx.public_url, tag.name, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "La visibilité de l’étiquette a bien été modifiée");
    }
    Ok(redirect_back(&request, "/").into_response())
}

// =============================================================================
// 10. SearchController
// =============================================================================

pub async fn search_index(request: Request) -> laravel::Result<Redirect> {
    let q = query_param(&request, "q").unwrap_or_default();
    let encoded: String = url_encode_query(&q);
    Ok(Redirect::to(&format!("https://noai.duckduckgo.com/?q={encoded}+site%3Alinuxfr.org")))
}

fn url_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(char::from(b)),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// =============================================================================
// 11. StatisticsController (all 12 endpoints)
// =============================================================================

pub async fn stats_tracker(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur le système de suivi".to_string(), "LinuxFr.org".to_string()];
    let states = TrackerStats::states().await.unwrap_or_default();
    let fixed_count = states.get("fixed").copied().unwrap_or(0);
    let average_time = TrackerStats::average_resolution_days().await.unwrap_or(0);
    let median_time = TrackerStats::median_resolution_days(fixed_count).await.unwrap_or(0);
    let distinct_users = TrackerStats::distinct_users().await.unwrap_or(0);
    let top_reporters = TrackerStats::top_reporters().await.unwrap_or_default();
    let top_reporters_max = top_reporters.iter().map(|r| r.cnt).max().unwrap_or(1).max(1);
    let good_workers = TrackerStats::good_workers().await.unwrap_or_default();
    let good_workers_max = good_workers.iter().map(|r| r.cnt).max().unwrap_or(1).max(1);

    let mut by_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for r in TrackerStats::by_year().await.unwrap_or_default() {
        let entry = by_year.entry(r.year.to_string()).or_insert_with(|| {
            BTreeMap::from([("opened".into(), 0), ("fixed".into(), 0), ("invalid".into(), 0)])
        });
        entry.insert(r.state, r.cnt);
    }
    let by_year_max = by_year
        .values()
        .flat_map(|m| m.values().copied())
        .max()
        .unwrap_or(1)
        .max(1);

    let mut by_month: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for r in TrackerStats::by_month().await.unwrap_or_default() {
        let e1 = by_month.entry(r.created).or_insert_with(|| {
            BTreeMap::from([("opened".into(), 0), ("fixed".into(), 0), ("invalid".into(), 0)])
        });
        *e1.entry("opened".to_string()).or_insert(0) += 1;
        if r.state != "opened" {
            let e2 = by_month.entry(r.updated).or_insert_with(|| {
                BTreeMap::from([("opened".into(), 0), ("fixed".into(), 0), ("invalid".into(), 0)])
            });
            *e2.entry(r.state).or_insert(0) += 1;
        }
    }
    let by_month_max = by_month
        .values()
        .flat_map(|m| m.values().copied())
        .max()
        .unwrap_or(1)
        .max(1);

    let by_category = TrackerStats::by_category().await.unwrap_or_default();
    let by_category_max = by_category.iter().map(|c| c.cnt).max().unwrap_or(1).max(1);

    render_view(
        "statistics.tracker",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "stats": {
                "states": states,
                "distinct_users": distinct_users,
                "average_time": average_time,
                "median_time": median_time,
                "top_reporters": top_reporters,
                "top_reporters_max": top_reporters_max,
                "good_workers": good_workers,
                "good_workers_max": good_workers_max,
                "by_year": by_year,
                "by_year_max": by_year_max,
                "by_month": by_month,
                "by_month_max": by_month_max,
                "by_category": by_category,
                "by_category_max": by_category_max,
            }
        }),
    )
}

pub async fn stats_prizes(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    let today = laravel::time::today();
    let (year, month) = match query_param(&request, "month") {
        Some(mstr) => {
            let parts: Vec<&str> = mstr.split('-').collect();
            if parts.len() == 2 {
                let m = parts[0].parse::<i8>().unwrap_or(today.month()).clamp(1, 12);
                let y = parts[1].parse::<i16>().unwrap_or(today.year()).clamp(1998, 2100);
                (y, m)
            } else {
                (today.year(), today.month())
            }
        }
        None => (today.year(), today.month()),
    };

    let paris = TimeZone::get("Europe/Paris").unwrap_or(TimeZone::UTC);
    let cur_date = Date::new(year, month, 1).unwrap_or(today);
    let prev_date = if month == 1 {
        Date::new(year - 1, 12, 1).unwrap_or(cur_date)
    } else {
        Date::new(year, month - 1, 1).unwrap_or(cur_date)
    };
    let next_date = if month == 12 {
        Date::new(year + 1, 1, 1).unwrap_or(cur_date)
    } else {
        Date::new(year, month + 1, 1).unwrap_or(cur_date)
    };
    let start_ts = cur_date.to_zoned_datetime(paris.clone()).map(|z| z.timestamp()).unwrap_or_else(|_| Timestamp::now());
    let end_ts = next_date.to_zoned_datetime(paris).map(|z| z.timestamp()).unwrap_or_else(|_| Timestamp::now());

    let month_label = format!("{} {}", crate::services::view_helpers::FRENCH_MONTHS[(month as usize - 1).min(11)], year);
    ctx.titles = vec![format!("Statistiques d’aide au choix des personnes primables — {month_label}"), "LinuxFr.org".to_string()];

    async fn hydrate_prize_nodes(rows: Vec<crate::models::PrizeNodeRow>, public_url: &str) -> Vec<(Value, i64)> {
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            if let Ok(Some(n)) = Node::find(r.node_id).await {
                if let Some(mut v) = build_render_item(&n, None, public_url, false).await {
                    if v.get("user").is_none_or(Value::is_null) {
                        if let Some(m) = v.as_object_mut() {
                            m.insert("user".into(), json!({ "id": 1, "name": "Anonyme", "slug": "anonyme", "cached_slug": "anonyme" }));
                        }
                    }
                    out.push((v, r.score));
                }
            }
        }
        out
    }
    async fn hydrate_prize_users(rows: Vec<crate::models::PrizeUserScoreRow>, public_url: &str) -> Vec<(Value, i64)> {
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            if let Ok(Some(u)) = User::find(r.user_id).await {
                out.push((user_to_json(&u, public_url), r.score));
            }
        }
        out
    }

    let best_score_news = hydrate_prize_nodes(PrizesStats::best_score(ContentKind::News, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let sum_comments_score_news = hydrate_prize_nodes(PrizesStats::sum_comments_score(ContentKind::News, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let longest_news: Vec<(Value, i64)> = PrizesStats::longest_news(start_ts, end_ts, 5)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|l| (json!({
            "id": l.id,
            "content_type": "News",
            "title": l.title,
            "slug": l.cached_slug,
            "path": format!("/news/{}", l.cached_slug),
            "user": { "id": 1, "name": "Collectif", "slug": "collectif" },
        }), l.total))
        .collect();
    let best_score_diary = hydrate_prize_nodes(PrizesStats::best_score(ContentKind::Diary, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let sum_comments_score_diary = hydrate_prize_nodes(PrizesStats::sum_comments_score(ContentKind::Diary, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let best_score_post = hydrate_prize_nodes(PrizesStats::best_score(ContentKind::Post, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let sum_comments_score_post = hydrate_prize_nodes(PrizesStats::sum_comments_score(ContentKind::Post, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;

    let top_authors_news = hydrate_prize_users(PrizesStats::top_authors(ContentKind::News, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let top_authors_diary = hydrate_prize_users(PrizesStats::top_authors(ContentKind::Diary, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let top_authors_tracker = hydrate_prize_users(PrizesStats::top_authors(ContentKind::Tracker, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let top_commenters_tracker = hydrate_prize_users(PrizesStats::top_commenters(ContentKind::Tracker, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;
    let top_commenters_post = hydrate_prize_users(PrizesStats::top_commenters(ContentKind::Post, start_ts, end_ts, 5).await.unwrap_or_default(), &ctx.public_url).await;

    render_view(
        "statistics.prizes",
        &ctx,
        json!({
            "stats": {
                "month_label": month_label,
                "prev_month": format!("{}-{}", prev_date.month(), prev_date.year()),
                "next_month": format!("{}-{}", next_date.month(), next_date.year()),
                "best_score_news": best_score_news,
                "sum_comments_score_news": sum_comments_score_news,
                "longest_news": longest_news,
                "best_score_diary": best_score_diary,
                "sum_comments_score_diary": sum_comments_score_diary,
                "best_score_post": best_score_post,
                "sum_comments_score_post": sum_comments_score_post,
                "top_authors_news": top_authors_news,
                "top_authors_diary": top_authors_diary,
                "top_authors_tracker": top_authors_tracker,
                "top_commenters_tracker": top_commenters_tracker,
                "top_commenters_post": top_commenters_post,
            }
        }),
    )
}

pub async fn stats_users(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur les utilisatrices et utilisateurs".to_string(), "LinuxFr.org".to_string()];

    let nb_users = UsersStats::nb_users().await.unwrap_or(0);
    let nb_accounts = UsersStats::nb_accounts().await.unwrap_or(0);
    let nb_recently_seen_accounts = UsersStats::nb_recently_seen_accounts().await.unwrap_or(0);
    let nb_waiting_accounts = UsersStats::nb_waiting_accounts().await.unwrap_or(0);
    let nb_closed_accounts = UsersStats::nb_closed_accounts().await.unwrap_or(0);
    let no_visit = UsersStats::no_visit().await.ok().flatten();
    let no_visit_json = json!({
        "avg": no_visit.as_ref().map(|n| n.avg.to_string()).unwrap_or_else(|| "0".to_string()),
        "stddev": no_visit.as_ref().map(|n| n.stddev.to_string()).unwrap_or_else(|| "0".to_string()),
    });

    let all_authors = UsersStats::nb_content_authors(None, None).await.unwrap_or_default();
    let yr_authors: HashMap<String, i64> = UsersStats::nb_content_authors(Some(365), None).await.unwrap_or_default().into_iter().map(|r| (r.content_type, r.cnt)).collect();
    let q_authors: HashMap<String, i64> = UsersStats::nb_content_authors(Some(90), None).await.unwrap_or_default().into_iter().map(|r| (r.content_type, r.cnt)).collect();
    let nb_content_authors: Vec<Value> = all_authors
        .into_iter()
        .map(|r| json!({
            "content_type": r.content_type,
            "cnt": r.cnt,
            "last_year": { "cnt": yr_authors.get(&r.content_type).copied().unwrap_or(0) },
            "last_3_months": { "cnt": q_authors.get(&r.content_type).copied().unwrap_or(0) },
        }))
        .collect();

    let nv_all = UsersStats::nb_news_versions_authors(None).await.unwrap_or(0);
    let nv_365 = UsersStats::nb_news_versions_authors(Some(365)).await.unwrap_or(0);
    let nv_90 = UsersStats::nb_news_versions_authors(Some(90)).await.unwrap_or(0);

    let c_all = UsersStats::nb_comment_authors(None).await.unwrap_or(0);
    let c_365 = UsersStats::nb_comment_authors(Some(365)).await.unwrap_or(0);
    let c_90 = UsersStats::nb_comment_authors(Some(90)).await.unwrap_or(0);

    let t_all = UsersStats::nb_tag_authors(None).await.unwrap_or(0);
    let t_365 = UsersStats::nb_tag_authors(Some(365)).await.unwrap_or(0);
    let t_90 = UsersStats::nb_tag_authors(Some(90)).await.unwrap_or(0);

    let mut filled = Map::new();
    for field in ["homesite", "jabber_id", "mastodon_url", "signature", "avatar"] {
        let cnt: i64 = match field {
            "homesite" => db::query!("SELECT COUNT(*) FROM users JOIN accounts ON users.id = accounts.user_id WHERE homesite IS NOT NULL AND homesite != '' AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY)").scalar().await?.unwrap_or(0),
            "jabber_id" => db::query!("SELECT COUNT(*) FROM users JOIN accounts ON users.id = accounts.user_id WHERE jabber_id IS NOT NULL AND jabber_id != '' AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY)").scalar().await?.unwrap_or(0),
            "mastodon_url" => db::query!("SELECT COUNT(*) FROM users JOIN accounts ON users.id = accounts.user_id WHERE mastodon_url IS NOT NULL AND mastodon_url != '' AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY)").scalar().await?.unwrap_or(0),
            "signature" => db::query!("SELECT COUNT(*) FROM users JOIN accounts ON users.id = accounts.user_id WHERE signature IS NOT NULL AND signature != '' AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY)").scalar().await?.unwrap_or(0),
            _ => db::query!("SELECT COUNT(*) FROM users JOIN accounts ON users.id = accounts.user_id WHERE avatar IS NOT NULL AND avatar != '' AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY)").scalar().await?.unwrap_or(0),
        };
        filled.insert(field.to_string(), json!(cnt));
    }

    let no_contents = UsersStats::accounts_with_no_contents().await.unwrap_or(0);
    let mut on_home = Map::new();
    for &(kind, bit) in AccountPreferences::HOME_TYPE_BITS {
        let mut cnt = UsersStats::preference_count(bit).await.unwrap_or(0);
        if matches!(kind, ContentKind::News | ContentKind::Poll) {
            cnt += no_contents;
        }
        on_home.insert(kind.as_str().to_string(), json!(cnt));
    }

    let preferences = json!({
        "sort_by_date_on_home": UsersStats::preference_count(AccountPreferences::SORT_BY_DATE_ON_HOME).await.unwrap_or(0),
        "hide_signature": UsersStats::preference_count(AccountPreferences::HIDE_SIGNATURE).await.unwrap_or(0),
        "hide_avatar": UsersStats::preference_count(AccountPreferences::HIDE_AVATAR).await.unwrap_or(0),
        "show_email": UsersStats::preference_count(AccountPreferences::SHOW_EMAIL).await.unwrap_or(0),
        "show_negative_nodes": UsersStats::preference_count(AccountPreferences::SHOW_NEGATIVE_NODES).await.unwrap_or(0),
        "board_in_sidebar": UsersStats::preference_count(AccountPreferences::BOARD_IN_SIDEBAR).await.unwrap_or(0),
    });

    let top_email_domains: Vec<Value> = UsersStats::top_email_domains().await.unwrap_or_default().into_iter().map(|r| json!({ "domain": r.label, "cnt": r.cnt })).collect();
    let top_xmpp_domains: Vec<Value> = UsersStats::top_xmpp_domains().await.unwrap_or_default().into_iter().map(|r| json!({ "domain": r.label, "cnt": r.cnt })).collect();
    let top_mastodon_domains: Vec<Value> = UsersStats::top_mastodon_domains().await.unwrap_or_default().into_iter().map(|r| json!({ "domain": r.label, "cnt": r.cnt })).collect();

    render_view(
        "statistics.users",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "stats": {
                "nb_users": nb_users,
                "nb_accounts": nb_accounts,
                "nb_recently_seen_accounts": nb_recently_seen_accounts,
                "nb_waiting_accounts": nb_waiting_accounts,
                "nb_closed_accounts": nb_closed_accounts,
                "no_visit": no_visit_json,
                "nb_content_authors": nb_content_authors,
                "nb_news_versions_authors": [{ "cnt": nv_all }],
                "nb_news_versions_authors_365": [{ "cnt": nv_365 }],
                "nb_news_versions_authors_90": [{ "cnt": nv_90 }],
                "nb_comment_authors": [{ "cnt": c_all }],
                "nb_comment_authors_365": [{ "cnt": c_365 }],
                "nb_comment_authors_90": [{ "cnt": c_90 }],
                "nb_tag_authors": [{ "cnt": t_all }],
                "nb_tag_authors_365": [{ "cnt": t_365 }],
                "nb_tag_authors_90": [{ "cnt": t_90 }],
                "filled": filled,
                "on_home": on_home,
                "preferences": preferences,
                "top_email_domains": top_email_domains,
                "top_xmpp_domains": top_xmpp_domains,
                "top_mastodon_domains": top_mastodon_domains,
                "by_style": UsersStats::by_style().await.unwrap_or_default(),
                "karma_base": UsersStats::KARMA_BASE,
                "by_karma": UsersStats::by_karma().await.unwrap_or_default(),
                "by_year": UsersStats::by_year().await.unwrap_or_default(),
                "slot_size": UsersStats::ACCOUNT_SLOT,
                "by_state": UsersStats::by_state().await.unwrap_or_default(),
            }
        }),
    )
}

pub async fn stats_anonymous(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur l’utilisateur Anonyme".to_string(), "LinuxFr.org".to_string()];

    let mut contents_per_type: BTreeMap<String, i64> = BTreeMap::new();
    let mut c_total = 0i64;
    for r in AnonymousStats::contents_per_type().await.unwrap_or_default() {
        c_total += r.cnt;
        contents_per_type.insert(r.content_type, r.cnt);
    }
    contents_per_type.insert("Total".into(), c_total);

    let mut contents_per_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut contents_per_year_max = 1i64;
    for r in AnonymousStats::contents_per_year().await.unwrap_or_default() {
        contents_per_year_max = contents_per_year_max.max(r.cnt);
        contents_per_year.entry(r.year.to_string()).or_default().insert(r.content_type, r.cnt);
    }

    let mut comments_per_type: BTreeMap<String, i64> = BTreeMap::new();
    for r in AnonymousStats::comments_per_type().await.unwrap_or_default() {
        comments_per_type.insert(r.content_type, r.cnt);
    }
    let mut taggings_per_type: BTreeMap<String, i64> = BTreeMap::new();
    for r in AnonymousStats::taggings_per_type().await.unwrap_or_default() {
        taggings_per_type.insert(r.content_type, r.cnt);
    }
    let mut taggings_per_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut taggings_per_year_max = 1i64;
    for r in AnonymousStats::taggings_per_year().await.unwrap_or_default() {
        taggings_per_year_max = taggings_per_year_max.max(r.cnt);
        taggings_per_year.entry(r.year.to_string()).or_default().insert(r.content_type, r.cnt);
    }

    render_view(
        "statistics.anonymous",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "stats": {
                "contents_per_type": contents_per_type,
                "contents_per_year": contents_per_year,
                "contents_per_year_max": contents_per_year_max,
                "comments_per_type": comments_per_type,
                "taggings_per_type": taggings_per_type,
                "taggings_per_year": taggings_per_year,
                "taggings_per_year_max": taggings_per_year_max,
            }
        }),
    )
}

pub async fn stats_collective(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur l’utilisateur Collectif".to_string(), "LinuxFr.org".to_string()];

    let mut contents_per_type: BTreeMap<String, i64> = BTreeMap::new();
    let mut c_total = 0i64;
    for r in CollectiveStats::contents_per_type().await.unwrap_or_default() {
        c_total += r.cnt;
        contents_per_type.insert(r.content_type, r.cnt);
    }
    contents_per_type.insert("Total".into(), c_total);

    let mut contents_per_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut contents_per_year_max = 1i64;
    for r in CollectiveStats::contents_per_year().await.unwrap_or_default() {
        contents_per_year_max = contents_per_year_max.max(r.cnt);
        contents_per_year.entry(r.year.to_string()).or_default().insert(r.content_type, r.cnt);
    }

    render_view(
        "statistics.collective",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "stats": {
                "contents_per_type": contents_per_type,
                "contents_per_year": contents_per_year,
                "contents_per_year_max": contents_per_year_max,
            }
        }),
    )
}

pub async fn stats_top(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Classement des auteurs par nombre de publications".to_string(), "LinuxFr.org".to_string()];
    let three_months_ago = Timestamp::now().minus(90.days());
    let hydrate = |rows: Vec<crate::models::PrizeUserScoreRow>, public_url: String| async move {
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            if let Ok(Some(u)) = User::find(r.user_id).await {
                out.push((user_to_json(&u, &public_url), r.score));
            }
        }
        out
    };
    let news_recent = hydrate(TopsStats::top_authors(ContentKind::News, Some(three_months_ago), 10).await.unwrap_or_default(), ctx.public_url.clone()).await;
    let news_all = hydrate(TopsStats::top_authors(ContentKind::News, None, 10).await.unwrap_or_default(), ctx.public_url.clone()).await;
    let diary_recent = hydrate(TopsStats::top_authors(ContentKind::Diary, Some(three_months_ago), 10).await.unwrap_or_default(), ctx.public_url.clone()).await;
    let diary_all = hydrate(TopsStats::top_authors(ContentKind::Diary, None, 10).await.unwrap_or_default(), ctx.public_url.clone()).await;

    render_view(
        "statistics.top",
        &ctx,
        json!({
            "stats": {
                "top_authors_news_recent": news_recent,
                "top_authors_news_all": news_all,
                "top_authors_diary_recent": diary_recent,
                "top_authors_diary_all": diary_all,
            }
        }),
    )
}

pub async fn stats_moderation(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur la modération".to_string(), "LinuxFr.org".to_string()];

    let amr_count: i64 = db::query!("SELECT COUNT(*) FROM accounts WHERE role IN ('admin', 'moderator')")
        .scalar()
        .await?
        .unwrap_or(0);
    let accept_threshold = News::accept_threshold(amr_count);
    let refuse_threshold = News::refuse_threshold(amr_count);

    let by_day: Vec<Value> = ModerationStats::by_day()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|r| json!({ "type": r.content_type, "d": r.d, "day": r.day, "cnt": r.cnt }))
        .collect();
    let by_day_max = by_day.iter().filter_map(|v| v.get("cnt").and_then(Value::as_i64)).max().unwrap_or(1).max(1);

    let avg_rows = ModerationStats::average_time().await.unwrap_or_default();
    let mut average_time = Vec::with_capacity(avg_rows.len());
    for r in avg_rows {
        let off_50 = u64::try_from((r.cnt / 2).max(0)).unwrap_or(0);
        let off_95 = u64::try_from(((r.cnt as f64 * 0.95) as i64).max(0)).unwrap_or(0);
        let m50 = ModerationStats::median_time(r.year, off_50).await.unwrap_or(0) / 3600;
        let m95 = ModerationStats::median_time(r.year, off_95).await.unwrap_or(0) / 3600;
        average_time.push(json!({
            "year": r.year,
            "cnt": r.cnt,
            "duration": r.duration.unwrap_or(0),
            "std": r.std.unwrap_or(0.0),
            "min": r.min.unwrap_or(0),
            "max": r.max.unwrap_or(0),
            "median_50": m50,
            "median_95": m95,
        }));
    }

    let mut acts_by_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut acts_by_year_max = 1i64;
    for &frag in ModerationStats::ACTS_OF_MODERATION {
        for r in ModerationStats::acts_by_year_and_log(frag).await.unwrap_or_default() {
            acts_by_year_max = acts_by_year_max.max(r.cnt);
            acts_by_year.entry(r.year.to_string()).or_default().insert(frag.to_string(), r.cnt);
        }
    }

    let now = Timestamp::now();
    let ts_7 = now.minus(7.days());
    let ts_31 = now.minus(31.days());
    let ts_90 = now.minus(90.days());

    let amr_accounts = Account::query()
        .filter(Account::role.eq(crate::models::AccountRole::Admin) | Account::role.eq(crate::models::AccountRole::Moderator))
        .get()
        .await
        .unwrap_or_default();
    let mut amr_users = Vec::with_capacity(amr_accounts.len());
    for acc in amr_accounts {
        let Some(uid) = acc.user_id else { continue };
        let Some(u) = User::find(uid).await.ok().flatten() else { continue };
        let last_row = ModerationStats::last_news_at(uid).await.ok().flatten();
        let week_row = ModerationStats::news_by_week(uid).await.ok().flatten();
        let last_news_at = last_row
            .as_ref()
            .and_then(|r| r.last.map(|d| format!("{d} ({} j)", r.days.unwrap_or(0))))
            .unwrap_or_else(|| "-".to_string());
        let news_this_year = week_row.map(|w| w.cnt).unwrap_or(0);
        let votes_31: i64 = if let Ok(mut conn) = redis::default_connection() {
            let keys: Vec<String> = conn.keys(format!("users/{}/nb_votes/*", acc.login)).await.unwrap_or_default();
            let mut sum = 0i64;
            for k in keys {
                sum += conn.get::<_, Option<String>>(&k).await.ok().flatten().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            }
            sum
        } else {
            0
        };
        amr_users.push(json!({
            "user": user_to_json(&u, &ctx.public_url),
            "mod_7": ModerationStats::nb_moderations_since(uid, Some(ts_7)).await.unwrap_or(0),
            "mod_31": ModerationStats::nb_moderations_since(uid, Some(ts_31)).await.unwrap_or(0),
            "mod_90": ModerationStats::nb_moderations_since(uid, Some(ts_90)).await.unwrap_or(0),
            "ed_7": ModerationStats::nb_editions_since(uid, Some(ts_7)).await.unwrap_or(0),
            "ed_31": ModerationStats::nb_editions_since(uid, Some(ts_31)).await.unwrap_or(0),
            "ed_90": ModerationStats::nb_editions_since(uid, Some(ts_90)).await.unwrap_or(0),
            "acts_31": ModerationStats::nb_acts_since(uid, Some(ts_31)).await.unwrap_or(0),
            "acts_90": ModerationStats::nb_acts_since(uid, Some(ts_90)).await.unwrap_or(0),
            "votes_31": votes_31,
            "last_news_at": last_news_at,
            "news_this_year": news_this_year,
        }));
    }

    let top_amr_rows = ModerationStats::top_amr(false).await.unwrap_or_default();
    let mut top_amr = Vec::with_capacity(top_amr_rows.len());
    for r in top_amr_rows {
        let nb_votes: i64 = if let Some(ref login) = r.login {
            redis::get(format!("users/{login}/nb_votes")).await.ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0)
        } else {
            0
        };
        let nb_editions = ModerationStats::nb_editions_since(r.moderator_id, None).await.unwrap_or(0);
        top_amr.push(json!({
            "name": r.name,
            "cached_slug": r.cached_slug,
            "login": r.login,
            "moderator_id": r.moderator_id,
            "cnt": r.cnt,
            "nb_votes": nb_votes,
            "nb_editions": nb_editions,
        }));
    }

    let yday = i64::from(laravel::time::today().day_of_year()).max(1);
    render_view(
        "statistics.moderation",
        &ctx,
        json!({
            "now": now.to_string(),
            "accept_threshold": accept_threshold,
            "refuse_threshold": refuse_threshold,
            "current_yday": yday,
            "amr_users": amr_users,
            "stats": {
                "by_day": by_day,
                "by_day_max": by_day_max,
                "average_time": average_time,
                "acts_by_year": acts_by_year,
                "acts_by_year_max": acts_by_year_max,
                "news_by_day": ModerationStats::news_this_year().await.unwrap_or(0),
                "amr_news_by_day": ModerationStats::amr_news_this_year().await.unwrap_or(0),
                "moderated_news_7": ModerationStats::moderated_news_since(Some(ts_7)).await.unwrap_or(0),
                "moderated_news_31": ModerationStats::moderated_news_since(Some(ts_31)).await.unwrap_or(0),
                "moderated_news_90": ModerationStats::moderated_news_since(Some(ts_90)).await.unwrap_or(0),
                "top_amr": top_amr,
            }
        }),
    )
}

pub async fn stats_redaction(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur la rédaction".to_string(), "LinuxFr.org".to_string()];
    let now = Timestamp::now();
    let week = now.minus(7.days());
    let month = now.minus(30.days());
    render_view(
        "statistics.redaction",
        &ctx,
        json!({
            "now": now.to_string(),
            "stats": {
                "top_week": RedactionStats::top(Some(week), 10).await.unwrap_or_default(),
                "top_month": RedactionStats::top(Some(month), 10).await.unwrap_or_default(),
                "top_created_week": RedactionStats::top_created(week, 10).await.unwrap_or_default(),
                "top_created_month": RedactionStats::top_created(month, 10).await.unwrap_or_default(),
                "top_edited_week": RedactionStats::top_edited(week, 10).await.unwrap_or_default(),
                "top_edited_month": RedactionStats::top_edited(month, 10).await.unwrap_or_default(),
            }
        }),
    )
}

async fn build_contents_stats_json() -> Value {
    let mut contents_map: BTreeMap<String, i64> = BTreeMap::from([
        ("Diary".into(), 0), ("Post".into(), 0), ("News".into(), 0),
        ("Tracker".into(), 0), ("Poll".into(), 0), ("WikiPage".into(), 0), ("Bookmark".into(), 0),
    ]);
    let mut total = 0i64;
    for r in ContentsStats::contents().await.unwrap_or_default() {
        total += r.cnt;
        contents_map.insert(r.content_type, r.cnt);
    }
    contents_map.insert("Total".into(), total);

    let news_map = ContentsStats::news_by_state().await.unwrap_or_default();
    let nb_news_authors = ContentsStats::nb_news_authors().await.unwrap_or(0);
    let nb_news_accounts = ContentsStats::nb_news_accounts().await.unwrap_or(0);

    let mut contents_by_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut contents_by_year_max = 1i64;
    for r in ContentsStats::contents_by_year().await.unwrap_or_default() {
        contents_by_year_max = contents_by_year_max.max(r.cnt);
        contents_by_year.entry(r.year.to_string()).or_default().insert(r.content_type, r.cnt);
    }

    let mut contents_by_month: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut contents_by_month_max = 1i64;
    for r in ContentsStats::contents_by_month().await.unwrap_or_default() {
        contents_by_month_max = contents_by_month_max.max(r.cnt);
        contents_by_month.entry(r.month).or_default().insert(r.content_type, r.cnt);
    }

    let contents_by_day = ContentsStats::contents_by_day().await.unwrap_or_default();
    let contents_by_day_max = contents_by_day.iter().map(|d| d.cnt).max().unwrap_or(1).max(1);

    let news_size: Vec<Value> = ContentsStats::news_size()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|r| json!({ "year": r.year, "cnt": r.cnt.and_then(|d| d.to_string().parse::<f64>().ok()).unwrap_or(0.0) as i64 }))
        .collect();
    let news_size_max = news_size.iter().filter_map(|v| v.get("cnt").and_then(Value::as_i64)).max().unwrap_or(1).max(1);

    let mut contents_by_license: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for r in ContentsStats::contents_by_license().await.unwrap_or_default() {
        let pct = r.pct.and_then(|d| d.to_string().parse::<f64>().ok()).unwrap_or(0.0) as i64;
        contents_by_license.entry(r.year.to_string()).or_default().insert(r.content_type, pct);
    }

    json!({
        "contents": contents_map,
        "news": news_map,
        "nb_news_authors": nb_news_authors,
        "nb_news_accounts": nb_news_accounts,
        "contents_by_year": contents_by_year,
        "contents_by_year_max": contents_by_year_max,
        "contents_by_month": contents_by_month,
        "contents_by_month_max": contents_by_month_max,
        "contents_by_day": contents_by_day,
        "contents_by_day_max": contents_by_day_max,
        "news_size": news_size,
        "news_size_max": news_size_max,
        "contents_by_license": contents_by_license,
    })
}

pub async fn stats_contents(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur les contenus".to_string(), "LinuxFr.org".to_string()];
    let stats = build_contents_stats_json().await;
    render_view(
        "statistics.contents",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "stats": stats,
        }),
    )
}

pub async fn stats_comments(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur les commentaires".to_string(), "LinuxFr.org".to_string()];

    let mut comments_map: BTreeMap<String, i64> = BTreeMap::from([
        ("Diary".into(), 0), ("Post".into(), 0), ("News".into(), 0),
        ("Tracker".into(), 0), ("Poll".into(), 0), ("WikiPage".into(), 0), ("Bookmark".into(), 0),
    ]);
    let mut total = 0i64;
    for r in crate::models::CommentsStats::comments_by_content_type().await.unwrap_or_default() {
        total += r.cnt;
        comments_map.insert(r.content_type, r.cnt);
    }
    comments_map.insert("Total".into(), total);

    let mut by_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut by_year_max = 1i64;
    let mut by_month: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut by_month_max = 1i64;
    let mut by_day: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_day_max = 1i64;

    if let Ok(mut conn) = redis::default_connection() {
        let mut ykeys: Vec<String> = conn.keys("stats/comments/year/*").await.unwrap_or_default();
        ykeys.sort();
        for k in ykeys {
            let parts: Vec<&str> = k.split('/').collect();
            if parts.len() >= 5 {
                let val: i64 = conn.get::<_, Option<String>>(&k).await.ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0);
                by_year_max = by_year_max.max(val);
                by_year.entry(parts[3].to_string()).or_default().insert(parts[4].to_string(), val);
            }
        }
        let mut mkeys: Vec<String> = conn.keys("stats/comments/month/*").await.unwrap_or_default();
        mkeys.sort();
        for k in mkeys {
            let parts: Vec<&str> = k.split('/').collect();
            if parts.len() >= 5 {
                let val: i64 = conn.get::<_, Option<String>>(&k).await.ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0);
                by_month_max = by_month_max.max(val);
                by_month.entry(parts[3].to_string()).or_default().insert(parts[4].to_string(), val);
            }
        }
        let mut dkeys: Vec<String> = conn.keys("stats/comments/wday/*").await.unwrap_or_default();
        dkeys.sort();
        for k in dkeys {
            if let Some(day) = k.split('/').last() {
                let val: i64 = conn.get::<_, Option<String>>(&k).await.ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0);
                by_day_max = by_day_max.max(val);
                by_day.insert(day.to_string(), val);
            }
        }
    }

    let contents = build_contents_stats_json().await;
    render_view(
        "statistics.comments",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "contents": contents,
            "stats": {
                "comments": comments_map,
                "comments_by_year": by_year,
                "comments_by_year_max": by_year_max,
                "comments_by_month": by_month,
                "comments_by_month_max": by_month_max,
                "comments_by_day": by_day,
                "comments_by_day_max": by_day_max,
            }
        }),
    )
}

pub async fn stats_tags(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur les étiquettes (tags)".to_string(), "LinuxFr.org".to_string()];

    let mut taggings_map: BTreeMap<String, i64> = BTreeMap::from([
        ("Diary".into(), 0), ("Post".into(), 0), ("News".into(), 0),
        ("Tracker".into(), 0), ("Poll".into(), 0), ("WikiPage".into(), 0), ("Bookmark".into(), 0),
    ]);
    let mut total = 0i64;
    for r in TagsStats::taggings_by_type().await.unwrap_or_default() {
        total += r.cnt;
        taggings_map.insert(r.content_type, r.cnt);
    }
    taggings_map.insert("Total".into(), total);

    let mut by_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut by_year_max = 1i64;
    for r in TagsStats::taggings_by_year().await.unwrap_or_default() {
        by_year_max = by_year_max.max(r.cnt);
        by_year.entry(r.year.to_string()).or_default().insert(r.content_type, r.cnt);
    }

    let mut by_month: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut by_month_max = 1i64;
    for r in TagsStats::taggings_by_month().await.unwrap_or_default() {
        by_month_max = by_month_max.max(r.cnt);
        by_month.entry(r.month).or_default().insert(r.content_type, r.cnt);
    }

    let by_day = TagsStats::taggings_by_day().await.unwrap_or_default();
    let by_day_max = by_day.iter().map(|d| d.cnt).max().unwrap_or(1).max(1);
    let contents = build_contents_stats_json().await;

    render_view(
        "statistics.tags",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "contents": contents,
            "stats": {
                "tags": TagsStats::total_tags().await.unwrap_or(0),
                "public_tags": TagsStats::public_tags().await.unwrap_or(0),
                "avg_taggings_count_1": TagsStats::avg_taggings_count(true).await.unwrap_or(0),
                "avg_taggings_count_0": TagsStats::avg_taggings_count(false).await.unwrap_or(0),
                "max_taggings_count_1": TagsStats::max_taggings_count(true).await.unwrap_or(0),
                "max_taggings_count_0": TagsStats::max_taggings_count(false).await.unwrap_or(0),
                "taggings": taggings_map,
                "taggings_by_year": by_year,
                "taggings_by_year_max": by_year_max,
                "taggings_by_month": by_month,
                "taggings_by_month_max": by_month_max,
                "taggings_by_day": by_day,
                "taggings_by_day_max": by_day_max,
            }
        }),
    )
}

pub async fn stats_applications(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Statistiques sur les applications (API OAuth2)".to_string(), "LinuxFr.org".to_string()];

    let mut access_tokens = BTreeMap::from([("00".to_string(), 0i64), ("10".into(), 0), ("11".into(), 0)]);
    let mut tok_total = 0i64;
    for r in ApplicationsStats::access_tokens_by_state().await.unwrap_or_default() {
        tok_total += r.cnt;
        access_tokens.insert(r.expired_revoked, r.cnt);
    }
    access_tokens.insert("total".into(), tok_total);

    let mut apps_by_year = BTreeMap::new();
    let mut apps_by_year_max = 1i64;
    for r in ApplicationsStats::applications_by_year().await.unwrap_or_default() {
        apps_by_year_max = apps_by_year_max.max(r.cnt);
        apps_by_year.insert(r.year.to_string(), r.cnt);
    }

    let mut grants_by_year = BTreeMap::new();
    let mut grants_by_year_max = 1i64;
    for r in ApplicationsStats::access_grants_by_year().await.unwrap_or_default() {
        grants_by_year_max = grants_by_year_max.max(r.cnt);
        grants_by_year.insert(r.year.to_string(), r.cnt);
    }

    let mut tokens_by_year: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut tokens_by_year_max = 1i64;
    for r in ApplicationsStats::access_tokens_by_year().await.unwrap_or_default() {
        tokens_by_year_max = tokens_by_year_max.max(r.cnt);
        tokens_by_year.entry(r.year.to_string()).or_default().insert(r.expired.to_string(), r.cnt);
    }

    render_view(
        "statistics.applications",
        &ctx,
        json!({
            "now": Timestamp::now().to_string(),
            "stats": {
                "applications": ApplicationsStats::applications_count().await.unwrap_or(0),
                "applications_distinct_owners": ApplicationsStats::applications_distinct_owners().await.unwrap_or(0),
                "access_grants": ApplicationsStats::access_grants_count().await.unwrap_or(0),
                "access_grants_distinct_applications": ApplicationsStats::access_grants_distinct_applications().await.unwrap_or(0),
                "access_tokens": access_tokens,
                "access_tokens_distinct_applications": ApplicationsStats::access_tokens_distinct_applications().await.unwrap_or(0),
                "applications_by_year": apps_by_year,
                "applications_by_year_max": apps_by_year_max,
                "access_grants_by_year": grants_by_year,
                "access_grants_by_year_max": grants_by_year_max,
                "access_tokens_by_year": tokens_by_year,
                "access_tokens_by_year_max": tokens_by_year_max,
            }
        }),
    )
}

// =============================================================================
// 12. StaticController
// =============================================================================

pub async fn static_submit_content(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Proposer un contenu".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "static.submit_content",
        &ctx,
        json!({
            "controller_name": "static",
            "action_name": "submit_content",
            "current_path": request.path(),
        }),
    )
}

pub async fn static_changelog(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Journal des modifications".to_string(), "LinuxFr.org".to_string()];
    let page = query_param(&request, "page")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0);
    let per_page = 15i64;
    let skip = page * per_page;

    let output = tokio::process::Command::new("git")
        .args(["log", "-n", &per_page.to_string(), &format!("--skip={skip}"), "--no-merges"])
        .output()
        .await;
    let commits = match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => String::new(),
    };

    render_view(
        "static.changelog",
        &ctx,
        json!({
            "controller_name": "static",
            "action_name": "changelog",
            "current_path": request.path(),
            "page": page,
            "commits": commits,
        }),
    )
}

pub async fn static_fallback(request: Request) -> laravel::Result<Response> {
    if *request.method() != Method::GET && *request.method() != Method::HEAD {
        return Ok(error_404());
    }
    let id = request.path().trim_start_matches('/').to_owned();
    if id.is_empty() || id.contains('/') {
        return Ok(error_404());
    }
    static_show_by_id(id, request).await
}

pub async fn static_show(Params(id): Params<String>, request: Request) -> laravel::Result<Response> {
    static_show_by_id(id, request).await
}

async fn static_show_by_id(id: String, request: Request) -> laravel::Result<Response> {
    let valid_slug = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !valid_slug {
        return Ok(error_404());
    }
    let Some(page) = Page::query().filter(Page::slug.eq(Some(id))).first().await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    let title = page.title.clone().unwrap_or_default();
    ctx.titles = vec![title.clone(), "LinuxFr.org".to_string()];
    ctx.description = title;
    render_view(
        "static.show",
        &ctx,
        json!({
            "controller_name": "static",
            "action_name": "show",
            "current_path": request.path(),
            "page": {
                "id": page.id,
                "slug": page.slug,
                "title": page.title,
                "body": page.body,
            }
        }),
    )
}

// =============================================================================
// Slug uniqueness helper
// =============================================================================

pub(crate) async fn unique_slug(table: &str, base: &str) -> String {
    let clean = if base.is_empty() { "contenu" } else { base };
    let mut candidate = clean.to_string();
    let mut idx = 2usize;
    loop {
        let count: i64 = match table {
            "news" => db::query!("SELECT COUNT(*) FROM news WHERE cached_slug = {candidate}").scalar().await.ok().flatten().unwrap_or(0),
            "diaries" => db::query!("SELECT COUNT(*) FROM diaries WHERE cached_slug = {candidate}").scalar().await.ok().flatten().unwrap_or(0),
            "bookmarks" => db::query!("SELECT COUNT(*) FROM bookmarks WHERE cached_slug = {candidate}").scalar().await.ok().flatten().unwrap_or(0),
            "posts" => db::query!("SELECT COUNT(*) FROM posts WHERE cached_slug = {candidate}").scalar().await.ok().flatten().unwrap_or(0),
            "polls" => db::query!("SELECT COUNT(*) FROM polls WHERE cached_slug = {candidate}").scalar().await.ok().flatten().unwrap_or(0),
            "trackers" => db::query!("SELECT COUNT(*) FROM trackers WHERE cached_slug = {candidate}").scalar().await.ok().flatten().unwrap_or(0),
            "wiki_pages" => db::query!("SELECT COUNT(*) FROM wiki_pages WHERE cached_slug = {candidate}").scalar().await.ok().flatten().unwrap_or(0),
            _ => 0,
        };
        if count == 0 {
            return candidate;
        }
        candidate = format!("{clean}-{idx}");
        idx += 1;
    }
}
