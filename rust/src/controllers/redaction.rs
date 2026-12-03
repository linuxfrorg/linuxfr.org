use laravel::db;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode, header};
use laravel::redis;
use laravel::routing::{Params, Router};
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use crate::controllers::common::{
    AuthenticatedAccount, build_layout_context, error_403, error_404, query_param, render_format,
    render_view, require_account, slugify,
};
use crate::models::{
    Account, BoardMessage, BoardType, FriendlyIdSlug, LangKeys, Link, News, NewsState,
    NewsVersion, Node, Paragraph, RedactionStats, Section, UriValidator, User,
};
use crate::services::auth::{self, ResourceAcl};
use crate::services::diff::diff_news_version;
use crate::services::pipeline::{self, PipelineContext};

pub fn register_routes(route: &mut Router) {
    route.get("/redaction", index);

    route.get("/redaction/news", news_index);
    route.get("/redaction/news.atom", news_index_atom);
    route.get("/redaction/news/moderation", news_moderation);
    route.get("/redaction/news/moderation.atom", news_moderation_atom);
    route.post("/redaction/news", news_create);
    route.get("/redaction/news/{id}", news_show);
    route.get("/redaction/news/{id}/edit", news_edit);
    route.on(
        &[laravel::http::Method::PUT, laravel::http::Method::PATCH],
        "/redaction/news/{id}",
        news_update,
    );
    route.get("/redaction/news/{id}/revisions/{revision}", news_revision);
    route.post("/redaction/news/{id}/submit", news_submit);
    route.post("/redaction/news/{id}/followup", news_followup);
    route.post("/redaction/news/{id}/erase", news_erase);
    route.post("/redaction/news/{id}/reassign", news_reassign);
    route.post("/redaction/news/{id}/urgent", news_urgent);
    route.post("/redaction/news/{id}/cancel_urgent", news_cancel_urgent);
    route.get("/redaction/news/{id}/reorganize", news_reorganize);
    route.put("/redaction/news/{id}/reorganized", news_reorganized);

    route.get("/redaction/news/{news_id}/links/new", links_new);
    route.post("/redaction/news/{news_id}/paragraphs", paragraphs_create);

    route.post("/redaction/links", links_create);
    route.get("/redaction/links/{id}/edit", links_edit);
    route.on(
        &[laravel::http::Method::PUT, laravel::http::Method::PATCH],
        "/redaction/links/{id}",
        links_update,
    );
    route.post("/redaction/links/{id}/unlock", links_unlock);

    route.get("/redaction/paragraphs/{id}", paragraphs_show);
    route.get("/redaction/paragraphs/{id}/edit", paragraphs_edit);
    route.on(
        &[laravel::http::Method::PUT, laravel::http::Method::PATCH],
        "/redaction/paragraphs/{id}",
        paragraphs_update,
    );
    route.post("/redaction/paragraphs/{id}/unlock", paragraphs_unlock);
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn strip_format_suffix(raw: &str) -> (&str, Option<&str>) {
    for ext in ["md", "atom", "json", "js"] {
        if let Some(stem) = raw.strip_suffix(&format!(".{ext}")) {
            return (stem, Some(ext));
        }
    }
    (raw, None)
}

async fn find_news_by_param(raw: &str, only_draft: bool) -> laravel::Result<Option<News>> {
    let (clean, _) = strip_format_suffix(raw);
    let mut query = News::query();
    if only_draft {
        query = query.filter(News::state.eq(NewsState::Draft));
    }
    if let Ok(id) = clean.parse::<i32>() {
        if let Some(n) = query.clone().filter(News::id.eq(id)).first().await? {
            return Ok(Some(n));
        }
    }
    if let Some(n) = query
        .clone()
        .filter(News::cached_slug.eq(clean))
        .first()
        .await?
    {
        return Ok(Some(n));
    }
    if let Some(slug_row) = FriendlyIdSlug::query()
        .filter(FriendlyIdSlug::slug.eq(Some(clean.to_owned())))
        .order_by(FriendlyIdSlug::id.desc())
        .first()
        .await?
    {
        if let (Some(stype), Some(sid)) = (slug_row.sluggable_type, slug_row.sluggable_id) {
            if stype.name() == "News" {
                return query.filter(News::id.eq(sid)).first().await;
            }
        }
    }
    Ok(None)
}

async fn find_node_for_news(news_id: i32) -> laravel::Result<Option<Node>> {
    let rows: Vec<Node> = db::query!(
        "SELECT * FROM nodes WHERE content_type = 'News' AND content_id = {news_id} LIMIT 1"
    )
    .select_as::<Node>()
    .await?;
    Ok(rows.into_iter().next())
}

async fn news_acl(news: &News, node: Option<&Node>, account: &Account) -> ResourceAcl {
    let amr_count: i64 = db::query!(
        "SELECT COUNT(*) FROM accounts WHERE role IN ('admin', 'moderator')"
    )
    .scalar()
    .await
    .unwrap_or(Some(0))
    .unwrap_or(0);

    let nid = news.id;
    let other_editors: i64 = if let Some(uid) = account.user_id {
        db::query!("SELECT COUNT(*) FROM news_versions WHERE news_id = {nid} AND user_id != {uid}")
            .scalar()
            .await
            .unwrap_or(Some(0))
            .unwrap_or(0)
    } else {
        1
    };
    let submitted_by_owner = node
        .and_then(|n| n.user_id)
        .is_some_and(|uid| Some(uid) == account.user_id);

    let state = match news.state {
        NewsState::Draft => auth::NewsState::Draft,
        NewsState::Candidate => auth::NewsState::Candidate,
        NewsState::Published => auth::NewsState::Published,
        NewsState::Refused | NewsState::Deleted => auth::NewsState::Refused,
    };

    ResourceAcl::News {
        state,
        public: node.is_some_and(|n| n.public),
        score: node.map_or(0, |n| n.score),
        accept_threshold: i32::try_from(News::accept_threshold(amr_count)).unwrap_or(0),
        refuse_threshold: i32::try_from(News::refuse_threshold(amr_count)).unwrap_or(0),
        owner_user_id: node.and_then(|n| n.user_id),
        too_old_for_comments: false,
        already_voted: false,
        only_edited_by_owner: submitted_by_owner && other_editors == 0,
    }
}

async fn mark_node_as_read(account_id: i32, node_id: i32) {
    let key = Node::reading_redis_key(node_id, account_id);
    let now_s = Timestamp::now().as_second().to_string();
    let _ = redis::set_ex(&key, &now_s, std::time::Duration::from_secs(Node::READING_TTL_SECONDS)).await;
}

async fn post_board_message(
    object_type: BoardType,
    object_id: Option<i32>,
    user_name: &str,
    user_url: &str,
    user_agent: &str,
    message: &str,
) -> laravel::Result<i64> {
    let id = redis::incr(BoardMessage::ID_COUNTER_KEY, 1).await? as i64;
    let msg_key = BoardMessage::msg_key(id);
    let chan_key = BoardMessage::chan_key(object_type, object_id);
    let now_ts = Timestamp::now().as_second().to_string();

    let clean_msg = BoardMessage::remove_control_chars(message);
    let mut conn = redis::default_connection()?;
    let _: () = redis::Commands::hset_multiple(
        &mut conn,
        &msg_key,
        &[
            ("msg", clean_msg.as_str()),
            ("ua", user_agent),
            ("user", user_name),
            ("url", user_url),
            ("date", now_ts.as_str()),
        ],
    )
    .await?;

    redis::lpush(&chan_key, id).await?;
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
    Ok(id)
}

async fn post_amr_notification(message: &str) {
    let wrapped = format!("<b>{message}</b>");
    let _ = post_board_message(BoardType::Amr, None, "Notification", "", "", &wrapped).await;
}

async fn load_board_messages(object_type: BoardType, object_id: Option<i32>, max: isize) -> Vec<Value> {
    let chan_key = BoardMessage::chan_key(object_type, object_id);
    let stop = if max <= 0 { -1 } else { max - 1 };
    let ids = redis::lrange(&chan_key, 0, stop).await.unwrap_or_default();
    let mut out = Vec::with_capacity(ids.len());
    for raw_id in ids {
        let Ok(id) = raw_id.parse::<i64>() else { continue };
        let vals = redis::hgetall(BoardMessage::msg_key(id)).await.unwrap_or_default();
        if vals.is_empty() {
            continue;
        }
        let msg = BoardMessage::from_redis_hash(id, object_type, object_id, &vals);
        let user_link = match msg.user_url.as_deref() {
            Some(u) if !u.is_empty() => format!("<a href=\"{u}\">{}</a>", msg.user_name),
            _ => msg.user_name.clone(),
        };
        let avatar_url = if let Some(u) = msg.user_url.as_deref() {
            if let Some(slug) = u.strip_prefix("/users/") {
                if let Ok(Some(user)) = User::query().filter(User::cached_slug.eq(slug)).first().await {
                    user.avatar_url("")
                } else {
                    User::DEFAULT_AVATAR_PATH.to_string()
                }
            } else {
                User::DEFAULT_AVATAR_PATH.to_string()
            }
        } else {
            User::DEFAULT_AVATAR_PATH.to_string()
        };
        let created_at = Timestamp::from_second(msg.created_at)
            .map(|t| t.to_string())
            .unwrap_or_default();
        out.push(json!({
            "id": id,
            "user_name": msg.user_name,
            "user_url": msg.user_url,
            "user_link": user_link,
            "user_agent": msg.user_agent,
            "avatar_url": avatar_url,
            "message": msg.message,
            "created_at": created_at,
        }));
    }
    out
}

async fn load_langs() -> Vec<(String, String)> {
    let codes = redis::lrange(LangKeys::LIST_KEY, 0, -1)
        .await
        .unwrap_or_default();
    if codes.is_empty() {
        return vec![
            ("Français".to_string(), "fr".to_string()),
            ("Anglais".to_string(), "en".to_string()),
        ];
    }
    let mut out = Vec::with_capacity(codes.len());
    for code in codes {
        let name = redis::get(LangKeys::item_key(&code))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| code.clone());
        out.push((name, code));
    }
    out
}

async fn is_valid_lang(code: &str) -> bool {
    let codes = redis::lrange(LangKeys::LIST_KEY, 0, -1)
        .await
        .unwrap_or_default();
    if codes.is_empty() {
        matches!(code, "fr" | "en" | "de" | "es" | "it" | "xx")
    } else {
        codes.iter().any(|c| c == code)
    }
}

async fn is_news_unlocked(news: &News) -> bool {
    if redis::get(news.lock_key()).await.ok().flatten().is_some() {
        return false;
    }
    let links = Link::query().filter(Link::news_id.eq(news.id)).get().await.unwrap_or_default();
    for l in links {
        if redis::get(l.lock_key()).await.ok().flatten().is_some() {
            return false;
        }
    }
    let paras = Paragraph::query().filter(Paragraph::news_id.eq(news.id)).get().await.unwrap_or_default();
    for p in paras {
        if redis::get(p.lock_key()).await.ok().flatten().is_some() {
            return false;
        }
    }
    true
}

async fn news_locker_name(news: &News) -> Option<String> {
    let raw = redis::get(news.lock_key()).await.ok().flatten()?;
    if let Ok(uid) = raw.parse::<i32>() {
        if let Ok(Some(u)) = User::find(uid).await {
            return u.name.or(Some(u.cached_slug));
        }
    }
    Some("quelqu’un".to_string())
}

async fn sync_news_from_paragraphs(news: &mut News, editor_user_id: Option<i32>) -> laravel::Result<()> {
    let first = Paragraph::query()
        .filter(Paragraph::news_id.eq(news.id) & Paragraph::second_part.eq(Some(false)))
        .order_by(Paragraph::position.asc())
        .get()
        .await?;
    let second = Paragraph::query()
        .filter(Paragraph::news_id.eq(news.id) & Paragraph::second_part.eq(Some(true)))
        .order_by(Paragraph::position.asc())
        .get()
        .await?;

    let wiki_body = first
        .iter()
        .filter_map(|p| p.wiki_body.as_deref())
        .collect::<Vec<_>>()
        .join("\n\n");
    let wiki_second_part = second
        .iter()
        .filter_map(|p| p.wiki_body.as_deref())
        .collect::<Vec<_>>()
        .join("\n\n");

    let rendered_body = if wiki_body.trim().is_empty() {
        String::new()
    } else {
        pipeline::wikify_ndm(&pipeline::render_async(&wiki_body, &PipelineContext::default()).await)
    };
    let rendered_second = if wiki_second_part.trim().is_empty() {
        String::new()
    } else {
        pipeline::wikify_ndm(&pipeline::render_async(&wiki_second_part, &PipelineContext::with_toc()).await)
    };

    let nid = news.id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE news SET body = {rendered_body}, second_part = {rendered_second}, updated_at = {now} WHERE id = {nid}"
    )
    .update()
    .await?;

    news.body = Some(rendered_body);
    news.second_part = Some(rendered_second);
    news.updated_at = Some(now);

    create_news_version(news, editor_user_id, &wiki_body, &wiki_second_part).await?;
    Ok(())
}

async fn create_news_version(
    news: &News,
    editor_user_id: Option<i32>,
    wiki_body: &str,
    wiki_second_part: &str,
) -> laravel::Result<NewsVersion> {
    let section = Section::find(news.section_id).await?;
    let section_title = section.as_ref().map_or("", |s| s.title.as_str());
    let version_title = format!("{section_title} : {}", news.title);

    let links = Link::query()
        .filter(Link::news_id.eq(news.id))
        .order_by(Link::id.asc())
        .get()
        .await
        .unwrap_or_default();
    let links_text = links
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");

    let nid = news.id;
    let max_ver: Option<i32> = db::query!("SELECT COALESCE(MAX(version), 0) FROM news_versions WHERE news_id = {nid}")
        .scalar()
        .await?;
    let next_ver = max_ver.unwrap_or(0) + 1;

    let uid = match editor_user_id {
        Some(id) => Some(id),
        None => Account::anonymous().await?.and_then(|a| a.user_id).or(Some(User::ANONYMOUS_USER_ID)),
    };

    NewsVersion::create()
        .news_id(news.id)
        .user_id(uid)
        .version(Some(next_ver))
        .title(Some(version_title))
        .body(Some(wiki_body.to_owned()))
        .second_part(Some(wiki_second_part.to_owned()))
        .links(Some(links_text))
        .await
}

async fn serialize_link_value(link: &Link) -> Value {
    let hits: i64 = redis::get(Link::hits_redis_key(link.id))
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    json!({
        "id": link.id,
        "news_id": link.news_id,
        "title": link.title,
        "url": link.url,
        "lang": link.lang,
        "nb_clicks": hits,
        "persisted": true,
    })
}

async fn serialize_paragraph_value(p: &Paragraph) -> Value {
    let lock_uid = redis::get(p.lock_key())
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i32>().ok());
    let locked_by_user = if let Some(uid) = lock_uid {
        User::find(uid).await.ok().flatten().map(|u| {
            let avatar = u.avatar_url("");
            json!({
                "id": u.id,
                "name": u.display_name(),
                "slug": u.cached_slug,
                "avatar_url": avatar,
            })
        })
    } else {
        None
    };

    json!({
        "id": p.id,
        "news_id": p.news_id,
        "position": p.position,
        "second_part": p.second_part,
        "part": p.part(),
        "body": p.body,
        "wiki_body": p.wiki_body,
        "locked_by_user": locked_by_user,
    })
}

async fn hydrate_news_for_redaction(
    news: &News,
    viewer: Option<&AuthenticatedAccount>,
) -> laravel::Result<Value> {
    let section = Section::find(news.section_id).await?;
    let node = find_node_for_news(news.id).await?;
    let owner = if let Some(uid) = node.as_ref().and_then(|n| n.user_id) {
        User::find(uid).await?
    } else {
        None
    };

    let links = Link::query()
        .filter(Link::news_id.eq(news.id))
        .order_by(Link::id.asc())
        .get()
        .await?;
    let mut link_vals = Vec::with_capacity(links.len());
    for l in &links {
        link_vals.push(serialize_link_value(l).await);
    }

    let paragraphs = Paragraph::query()
        .filter(Paragraph::news_id.eq(news.id))
        .order_by(Paragraph::position.asc())
        .get()
        .await?;
    let mut first_part = Vec::new();
    let mut second_part = Vec::new();
    let mut wiki_first = Vec::new();
    let mut wiki_second = Vec::new();
    for p in &paragraphs {
        let pv = serialize_paragraph_value(p).await;
        if matches!(p.second_part, Some(true)) {
            if let Some(w) = &p.wiki_body {
                wiki_second.push(w.as_str());
            }
            second_part.push(pv);
        } else {
            if let Some(w) = &p.wiki_body {
                wiki_first.push(w.as_str());
            }
            first_part.push(pv);
        }
    }

    let versions = NewsVersion::query()
        .filter(NewsVersion::news_id.eq(news.id))
        .order_by(NewsVersion::version.desc())
        .get()
        .await?;
    let mut version_vals = Vec::with_capacity(versions.len());
    for v in &versions {
        let author_name = if let Some(uid) = v.user_id {
            User::find(uid)
                .await
                .ok()
                .flatten()
                .map(|u| u.display_name().to_owned())
                .unwrap_or_else(|| "Anonyme".to_string())
        } else {
            "Anonyme".to_string()
        };
        version_vals.push(json!({
            "id": v.id,
            "version": v.version,
            "message": v.message(),
            "author_name": author_name,
            "created_at": v.created_at.map(|t| t.to_string()),
        }));
    }

    let attendees_raw = news.attendees().await.unwrap_or_default();
    let mut attendees_vals = Vec::with_capacity(attendees_raw.len());
    let mut edited_by_vals = Vec::new();
    let owner_uid = node.as_ref().and_then(|n| n.user_id).unwrap_or(1);
    for a in &attendees_raw {
        let u = User::find(a.id).await.ok().flatten();
        let avatar_url = u
            .as_ref()
            .map_or_else(|| User::DEFAULT_AVATAR_PATH.to_string(), |u| u.avatar_url(""));
        let name = a.name.clone().unwrap_or_else(|| a.cached_slug.clone());
        let obj = json!({
            "id": a.id,
            "name": name,
            "slug": a.cached_slug,
            "cached_slug": a.cached_slug,
            "avatar_url": avatar_url,
            "nb_editions": a.nb_editions,
        });
        if a.id != owner_uid {
            edited_by_vals.push(obj.clone());
        }
        attendees_vals.push(obj);
    }

    let nid = news.id;
    let nb_editors_rows: Option<i64> = db::query!("SELECT COUNT(DISTINCT user_id) FROM news_versions WHERE news_id = {nid}")
        .scalar()
        .await
        .unwrap_or(Some(1));
    let nb_editors = (nb_editors_rows.unwrap_or(1) - 1).max(0);

    let urgent = redis::sismember(News::URGENT_REDIS_SET, news.id)
        .await
        .unwrap_or(false);
    let second_part_toc = news
        .second_part
        .as_deref()
        .map(pipeline::toc_for)
        .unwrap_or_default();

    let (can_reassign, can_erase, can_followup, submitted_by_current) = if let Some(v) = viewer {
        let acl = news_acl(news, node.as_ref(), &v.account).await;
        let auth_acc = v.to_account_auth();
        (
            auth::can_reassign(Some(&auth_acc), &acl),
            auth::can_erase(Some(&auth_acc), &acl),
            auth::can_followup(Some(&auth_acc), &acl),
            node.as_ref()
                .and_then(|n| n.user_id)
                .is_some_and(|uid| Some(uid) == v.account.user_id),
        )
    } else {
        (false, false, false, false)
    };

    let board_status = if let (Some(v), Some(n)) = (viewer, node.as_ref()) {
        let last_msg = load_board_messages(BoardType::News, Some(news.id), 1).await;
        let msg_ts = last_msg
            .first()
            .and_then(|m| m.get("created_at").and_then(Value::as_str))
            .unwrap_or("");
        let read_ts: Option<i64> = redis::get(Node::reading_redis_key(n.id, v.account.id))
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok());
        if read_ts.is_some() && !msg_ts.is_empty() {
            "read"
        } else {
            "not_read"
        }
    } else {
        "not_read"
    };

    let sec_val = section.map(|s| {
        json!({
            "id": s.id,
            "title": s.title,
            "slug": s.cached_slug,
            "cached_slug": s.cached_slug,
            "image": s.image_path(),
        })
    });

    let node_val = node.as_ref().map(|n| {
        json!({
            "id": n.id,
            "user_id": n.user_id,
            "public": n.public,
            "cc_licensed": n.cc_licensed,
            "score": n.score,
            "created_at": n.created_at.map(|t| t.to_string()),
            "board_status": board_status,
        })
    });

    let user_val = owner.map(|u| {
        json!({
            "id": u.id,
            "name": u.display_name(),
            "slug": u.cached_slug,
            "cached_slug": u.cached_slug,
            "avatar_url": u.avatar_url(""),
        })
    });

    Ok(json!({
        "id": news.id,
        "state": news.state.as_str(),
        "draft": news.is_draft(),
        "published": news.is_published(),
        "title": news.title,
        "slug": news.cached_slug,
        "cached_slug": news.cached_slug,
        "section_id": news.section_id,
        "section": sec_val,
        "author_name": news.author_name,
        "author_email": news.author_email,
        "body": news.body,
        "second_part": news.second_part,
        "wiki_body": wiki_first.join("\n\n"),
        "wiki_second_part": wiki_second.join("\n\n"),
        "second_part_toc": second_part_toc,
        "created_at": news.created_at.map(|t| t.to_string()),
        "updated_at": news.updated_at.map(|t| t.to_string()),
        "node": node_val,
        "user": user_val,
        "links": link_vals,
        "paragraphs": first_part.iter().chain(second_part.iter()).cloned().collect::<Vec<_>>(),
        "paragraphs_in_first_part": first_part,
        "paragraphs_in_second_part": second_part,
        "versions": version_vals,
        "attendees": attendees_vals,
        "edited_by": edited_by_vals,
        "nb_editors": nb_editors,
        "urgent": urgent,
        "can_reassign": can_reassign,
        "can_erase": can_erase,
        "can_followup": can_followup,
        "submitted_by_current": submitted_by_current,
    }))
}

fn compute_text_stats(news: &News) -> Value {
    let combined = format!(
        "{}\n{}",
        news.body.as_deref().unwrap_or(""),
        news.second_part.as_deref().unwrap_or("")
    );
    let mut in_tag = false;
    let mut plain = String::with_capacity(combined.len());
    for ch in combined.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                plain.push(' ');
            }
            c if !in_tag => plain.push(c),
            _ => {}
        }
    }
    let chars = plain.chars().filter(|c| !c.is_whitespace()).count();
    let words = plain.split_whitespace().count();
    let sentences = plain
        .split(['.', '!', '?'])
        .filter(|s| !s.trim().is_empty())
        .count();
    json!({
        "sentences": sentences,
        "words": words,
        "chars": chars,
    })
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

fn extract_i32(root: &Value, group: &str, field: &str) -> Option<i32> {
    let val = extract_nested(root, group, field)?;
    if let Some(n) = val.as_i64() {
        i32::try_from(n).ok()
    } else if let Some(s) = val.as_str() {
        s.trim().parse::<i32>().ok()
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn index(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Rédaction".to_string(), "LinuxFr.org".to_string()];
    ctx.feeds = vec![
        (
            "/redaction/news.atom".to_string(),
            "Flux atom des dépêches en cours de rédaction".to_string(),
        ),
        (
            "/redaction/news/moderation.atom".to_string(),
            "Flux Atom des dépêches en cours de modération".to_string(),
        ),
    ];

    let boards = load_board_messages(BoardType::Writing, None, 25).await;
    let drafts_raw = News::query()
        .filter(News::state.eq(NewsState::Draft))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let mut drafts = Vec::with_capacity(drafts_raw.len());
    for d in &drafts_raw {
        drafts.push(hydrate_news_for_redaction(d, ctx.current_account.as_ref()).await?);
    }

    let candidates_raw = News::query()
        .filter(News::state.eq(NewsState::Candidate))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let mut candidates = Vec::with_capacity(candidates_raw.len());
    for c in &candidates_raw {
        candidates.push(json!({
            "id": c.id,
            "title": c.title,
            "slug": c.cached_slug,
            "cached_slug": c.cached_slug,
        }));
    }

    let since = Timestamp::from_second(Timestamp::now().as_second() - 30 * 86_400)
        .unwrap_or_else(|_| Timestamp::now());
    let top_month = RedactionStats::top(Some(since), 10)
        .await
        .unwrap_or_default();
    let random_tip = Timestamp::now().as_second().rem_euclid(5);

    render_view(
        "redaction.index",
        &ctx,
        json!({
            "boards": boards,
            "drafts": drafts,
            "news": candidates,
            "stats": { "top_month": top_month },
            "random_tip": random_tip,
            "board_object_type": "Writing",
            "board_object_id": "",
            "board_chan": "writing",
        }),
    )
}

pub async fn news_index(request: Request) -> laravel::Result<Response> {
    if query_param(&request, "format").as_deref() == Some("atom")
        || request
            .header("accept")
            .is_some_and(|a| a.contains("application/atom+xml"))
    {
        return news_index_atom(request).await;
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouvelles dépêches".to_string(), "LinuxFr.org".to_string()];
    let raw = News::query()
        .filter(News::state.eq(NewsState::Draft))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let mut news_list = Vec::with_capacity(raw.len());
    for n in &raw {
        news_list.push(hydrate_news_for_redaction(n, ctx.current_account.as_ref()).await?);
    }
    render_view("redaction.news.index", &ctx, json!({ "news": news_list }))
}

pub async fn news_index_atom(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let raw = News::query()
        .filter(News::state.eq(NewsState::Draft))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let mut news_list = Vec::with_capacity(raw.len());
    for n in &raw {
        news_list.push(hydrate_news_for_redaction(n, ctx.current_account.as_ref()).await?);
    }
    render_format(
        "redaction.news.index_atom",
        "application/atom+xml; charset=utf-8",
        &ctx,
        json!({ "news": news_list, "news_list": news_list }),
    )
}

pub async fn news_moderation(request: Request) -> laravel::Result<Response> {
    if query_param(&request, "format").as_deref() == Some("atom")
        || request
            .header("accept")
            .is_some_and(|a| a.contains("application/atom+xml"))
    {
        return news_moderation_atom(request).await;
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modération".to_string(), "LinuxFr.org".to_string()];
    let raw = News::query()
        .filter(News::state.eq(NewsState::Candidate))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let mut news_list = Vec::with_capacity(raw.len());
    for n in &raw {
        news_list.push(hydrate_news_for_redaction(n, ctx.current_account.as_ref()).await?);
    }
    render_view("redaction.news.index", &ctx, json!({ "news": news_list }))
}

pub async fn news_moderation_atom(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let raw = News::query()
        .filter(News::state.eq(NewsState::Candidate))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let mut news_list = Vec::with_capacity(raw.len());
    for n in &raw {
        news_list.push(hydrate_news_for_redaction(n, ctx.current_account.as_ref()).await?);
    }
    render_format(
        "redaction.news.moderation_atom",
        "application/atom+xml; charset=utf-8",
        &ctx,
        json!({ "news": news_list, "news_list": news_list }),
    )
}

pub async fn news_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };

    let max_id: Option<i32> = db::query!("SELECT COALESCE(MAX(id), 0) FROM news").scalar().await?;
    let next_num = max_id.unwrap_or(0) + 1;
    let title = format!("Nouvelle dépêche nᵒ\u{00a0}{next_num}");
    let mut slug = slugify(&title);
    if slug.is_empty() {
        slug = format!("nouvelle-depeche-no-{next_num}");
    }

    let section_id = Section::default_section()
        .await?
        .map_or(1, |s| s.id);
    let author_name = auth_acc
        .user
        .as_ref()
        .and_then(|u| u.name.clone())
        .unwrap_or_else(|| auth_acc.account.login.clone());

    let body_html = pipeline::wikify_ndm(
        &pipeline::render_async(News::DEFAULT_FIRST_PART, &PipelineContext::default()).await,
    );
    let second_html = pipeline::wikify_ndm(
        &pipeline::render_async(News::DEFAULT_SECOND_PART, &PipelineContext::with_toc()).await,
    );
    let now = Timestamp::now();
    let submitted_at = Timestamp::from_second(now.as_second() + 365 * 86_400).unwrap_or(now);

    let news = News::create()
        .state(NewsState::Draft)
        .title(title.clone())
        .cached_slug(slug.clone())
        .section_id(section_id)
        .author_name(author_name)
        .author_email(auth_acc.account.email.clone())
        .body(Some(body_html.clone()))
        .second_part(Some(second_html.clone()))
        .submitted_at(Some(submitted_at))
        .await?;

    let nid = news.id;
    let uid = auth_acc.account.user_id;
    db::query!(
        "INSERT INTO nodes (content_id, content_type, user_id, public, cc_licensed, score, interest, comments_count, created_at, updated_at) \
         VALUES ({nid}, 'News', {uid}, 0, 1, 0, 0, 0, {now}, {now})"
    )
    .insert()
    .await?;

    Paragraph::create()
        .news_id(nid)
        .position(Some(1))
        .second_part(Some(false))
        .body(Some(body_html))
        .wiki_body(Some(News::DEFAULT_FIRST_PART.to_string()))
        .await?;
    Paragraph::create()
        .news_id(nid)
        .position(Some(2))
        .second_part(Some(true))
        .body(Some(second_html))
        .wiki_body(Some(News::DEFAULT_SECOND_PART.to_string()))
        .await?;

    create_news_version(
        &news,
        uid,
        News::DEFAULT_FIRST_PART,
        News::DEFAULT_SECOND_PART,
    )
    .await?;

    let welcome = "Merci d’avoir initié cette rédaction coopérative ! \
        Durant toute la phase de rédaction, vous pourrez utiliser la présente \
        messagerie instantanée pour discuter avec les participants.";
    let _ = post_board_message(
        BoardType::News,
        Some(nid),
        News::LINUXFR_BOT,
        "",
        "",
        welcome,
    )
    .await;

    Ok(Redirect::to(format!("/redaction/news/{}", news.cached_slug)).into_response())
}

pub async fn news_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };

    let (clean_id, ext) = strip_format_suffix(&raw_id);
    let Some(news) = find_news_by_param(clean_id, true).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let is_md = ext == Some("md") || query_param(&request, "format").as_deref() == Some("md");
    if is_md {
        let first = Paragraph::query()
            .filter(Paragraph::news_id.eq(news.id) & Paragraph::second_part.eq(Some(false)))
            .order_by(Paragraph::position.asc())
            .get()
            .await?;
        let second = Paragraph::query()
            .filter(Paragraph::news_id.eq(news.id) & Paragraph::second_part.eq(Some(true)))
            .order_by(Paragraph::position.asc())
            .get()
            .await?;
        let md = format!(
            "# {}\n\n{}\n\n{}",
            news.title,
            first
                .iter()
                .filter_map(|p| p.wiki_body.as_deref())
                .collect::<Vec<_>>()
                .join("\n\n"),
            second
                .iter()
                .filter_map(|p| p.wiki_body.as_deref())
                .collect::<Vec<_>>()
                .join("\n\n"),
        );
        return Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
                (
                    header::CACHE_CONTROL,
                    "no-cache, no-store, must-revalidate, max-age=0",
                ),
            ],
            md,
        )
            .into_response());
    }

    if clean_id != news.cached_slug {
        return Ok(Redirect::to(format!("/redaction/news/{}", news.cached_slug))
            .status(StatusCode::MOVED_PERMANENTLY)
            .into_response());
    }

    if let Some(ref n) = node {
        mark_node_as_read(auth_acc.account.id, n.id).await;
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![news.title.clone(), "LinuxFr.org".to_string()];

    let news_val = hydrate_news_for_redaction(&news, Some(&auth_acc)).await?;
    let boards = load_board_messages(BoardType::News, Some(news.id), 0).await;
    let news_stats = compute_text_stats(&news);
    let collective_id = User::collective()
        .await?
        .map_or(User::ANONYMOUS_USER_ID, |u| u.id);

    let mut resp = render_view(
        "redaction.news.show",
        &ctx,
        json!({
            "news": news_val,
            "boards": boards,
            "news_stats": news_stats,
            "board_object_type": "News",
            "board_object_id": news.id,
            "board_chan": format!("news/{}", news.id),
            "collective_user_id": collective_id,
        }),
    )?;
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-store, must-revalidate, max-age=0"),
    );
    Ok(resp)
}

pub async fn news_revision(
    Params((raw_id, revision)): Params<(String, i32)>,
    request: Request,
) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let Some(version) = NewsVersion::query()
        .filter(NewsVersion::news_id.eq(news.id) & NewsVersion::version.eq(Some(revision)))
        .first()
        .await?
    else {
        return Ok(error_404());
    };

    let prev = NewsVersion::query()
        .filter(NewsVersion::news_id.eq(news.id) & NewsVersion::version.lt(Some(revision)))
        .order_by(NewsVersion::version.desc())
        .first()
        .await?;
    let next = NewsVersion::query()
        .filter(NewsVersion::news_id.eq(news.id) & NewsVersion::version.gt(Some(revision)))
        .order_by(NewsVersion::version.asc())
        .first()
        .await?;

    let diff = diff_news_version(
        prev.as_ref().and_then(|p| p.title.as_deref()),
        version.title.as_deref(),
        prev.as_ref().and_then(|p| p.body.as_deref()),
        version.body.as_deref(),
        prev.as_ref().and_then(|p| p.links.as_deref()),
        version.links.as_deref(),
        prev.as_ref().and_then(|p| p.second_part.as_deref()),
        version.second_part.as_deref(),
    );

    let author_name = if let Some(uid) = version.user_id {
        User::find(uid)
            .await?
            .map(|u| u.display_name().to_owned())
            .unwrap_or_else(|| "Anonyme".to_string())
    } else {
        "Anonyme".to_string()
    };

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![news.title.clone(), "LinuxFr.org".to_string()];

    render_view(
        "redaction.news.revision",
        &ctx,
        json!({
            "news": {
                "id": news.id,
                "title": news.title,
                "slug": news.cached_slug,
                "cached_slug": news.cached_slug,
                "draft": news.is_draft(),
            },
            "version": {
                "id": version.id,
                "version": version.version,
                "title": version.title,
                "body": version.body,
                "links": version.links,
                "second_part": version.second_part,
                "message": version.message(),
                "author_name": author_name,
                "created_at": version.created_at.map(|t| t.to_string()),
                "higher_item": prev.as_ref().map(|p| json!({ "version": p.version })),
                "lower_item": next.as_ref().map(|n| json!({ "version": n.version })),
            },
            "previous": prev.as_ref().map(|p| json!({
                "title": p.title,
                "body": p.body,
                "links": p.links,
                "second_part": p.second_part,
            })),
            "diff_title": diff.title,
            "diff_body": diff.body,
            "diff_links": diff.links,
            "diff_second_part": diff.second_part,
        }),
    )
}

pub async fn news_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, true).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let ctx = build_layout_context(&request).await?;
    let sections = Section::published().await?;
    let news_val = hydrate_news_for_redaction(&news, Some(&auth_acc)).await?;
    render_view(
        "redaction.news._form",
        &ctx,
        json!({
            "news": news_val,
            "sections_published": sections,
        }),
    )
}

pub async fn news_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut news) = find_news_by_param(&raw_id, true).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "news", "title")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| news.title.clone());
    let section_id = extract_i32(&input, "news", "section_id").unwrap_or(news.section_id);
    let new_slug = if title != news.title {
        let s = slugify(&title);
        if s.is_empty() { news.cached_slug.clone() } else { s }
    } else {
        news.cached_slug.clone()
    };

    let nid = news.id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE news SET title = {title}, cached_slug = {new_slug}, section_id = {section_id}, updated_at = {now} WHERE id = {nid}"
    )
    .update()
    .await?;

    news.title = title;
    news.cached_slug = new_slug;
    news.section_id = section_id;

    let first = Paragraph::query()
        .filter(Paragraph::news_id.eq(nid) & Paragraph::second_part.eq(Some(false)))
        .order_by(Paragraph::position.asc())
        .get()
        .await?;
    let second = Paragraph::query()
        .filter(Paragraph::news_id.eq(nid) & Paragraph::second_part.eq(Some(true)))
        .order_by(Paragraph::position.asc())
        .get()
        .await?;
    let wb = first.iter().filter_map(|p| p.wiki_body.as_deref()).collect::<Vec<_>>().join("\n\n");
    let ws = second.iter().filter_map(|p| p.wiki_body.as_deref()).collect::<Vec<_>>().join("\n\n");
    create_news_version(&news, auth_acc.account.user_id, &wb, &ws).await?;

    if let Some(ref n) = node {
        mark_node_as_read(auth_acc.account.id, n.id).await;
    }

    let ctx = build_layout_context(&request).await?;
    let news_val = hydrate_news_for_redaction(&news, Some(&auth_acc)).await?;
    render_view("redaction.news._short", &ctx, json!({ "news": news_val }))
}

pub async fn news_reassign(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    let auth_user = auth_acc.to_account_auth();
    if !auth::can_update(Some(&auth_user), &acl) || !auth::can_reassign(Some(&auth_user), &acl) {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    let target_uid = query_param(&request, "user_id")
        .and_then(|s| s.parse::<i32>().ok())
        .or_else(|| extract_i32(&input, "news", "user_id"));

    if let Some(uid) = target_uid {
        if let Some(target_user) = User::find(uid).await? {
            let target_account = Account::query()
                .filter(Account::user_id.eq(Some(target_user.id)))
                .first()
                .await?;
            let new_name = target_user.display_name().to_owned();
            let new_email = target_account
                .map(|a| a.email)
                .unwrap_or_else(|| User::COLLECTIVE_EMAIL.to_string());
            if let Some(ref n) = node {
                let node_id = n.id;
                let tuid = target_user.id;
                db::query!("UPDATE nodes SET user_id = {tuid} WHERE id = {node_id}")
                    .update()
                    .await?;
            }
            let nid = news.id;
            db::query!("UPDATE news SET author_name = {new_name}, author_email = {new_email} WHERE id = {nid}")
                .update()
                .await?;

            let editor_name = auth_acc
                .user
                .as_ref()
                .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
            let editor_url = auth_acc
                .user
                .as_ref()
                .map(|u| format!("/users/{}", u.cached_slug))
                .unwrap_or_default();
            let msg = format!("La paternité de la dépêche revient maintenant à {new_name}");
            let _ = post_board_message(BoardType::News, Some(nid), editor_name, &editor_url, "", &msg).await;
        }
    }

    let ns = if news.is_draft() { "redaction" } else { "moderation" };
    Ok(Redirect::to(format!("/{ns}/news/{}", news.cached_slug))
        .with("notice", "L’auteur initial de la dépêche a été changé")
        .into_response())
}

pub async fn news_reorganize(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let uid = auth_acc.account.user_id.unwrap_or(auth_acc.account.id);
    // Check if any link or paragraph is locked by another user
    let links = Link::query().filter(Link::news_id.eq(news.id)).get().await?;
    for l in &links {
        if let Some(locker) = redis::get(l.lock_key()).await.ok().flatten() {
            if locker.parse::<i32>().ok() != Some(uid) {
                return Ok((
                    StatusCode::FORBIDDEN,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "Désolé, un verrou a déjà été posé sur cette dépêche !",
                )
                    .into_response());
            }
        }
    }
    let paras = Paragraph::query().filter(Paragraph::news_id.eq(news.id)).get().await?;
    for p in &paras {
        if let Some(locker) = redis::get(p.lock_key()).await.ok().flatten() {
            if locker.parse::<i32>().ok() != Some(uid) {
                return Ok((
                    StatusCode::FORBIDDEN,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "Désolé, un verrou a déjà été posé sur cette dépêche !",
                )
                    .into_response());
            }
        }
    }
    if let Some(locker) = redis::get(news.lock_key()).await.ok().flatten() {
        if locker.parse::<i32>().ok() != Some(uid) {
            return Ok((
                StatusCode::FORBIDDEN,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                "Désolé, un verrou a déjà été posé sur cette dépêche !",
            )
                .into_response());
        }
    }
    let _ = redis::set_ex(news.lock_key(), uid.to_string(), std::time::Duration::from_secs(1800)).await;

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![news.title.clone(), "LinuxFr.org".to_string()];
    let news_val = hydrate_news_for_redaction(&news, Some(&auth_acc)).await?;
    let sections = Section::published().await?;
    let langs = load_langs().await;
    let boards = load_board_messages(BoardType::News, Some(news.id), 0).await;

    render_view(
        "redaction.news.reorganize",
        &ctx,
        json!({
            "news": news_val,
            "sections_published": sections,
            "langs": langs,
            "boards": boards,
            "board_object_type": "News",
            "board_object_id": news.id,
            "board_chan": format!("news/{}", news.id),
        }),
    )
}

pub async fn news_reorganized(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut news) = find_news_by_param(&raw_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "news", "title")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| news.title.clone());
    let section_id = extract_i32(&input, "news", "section_id").unwrap_or(news.section_id);
    let wiki_body = extract_str(&input, "news", "wiki_body").unwrap_or_default();
    let wiki_second_part = extract_str(&input, "news", "wiki_second_part").unwrap_or_default();

    let new_slug = if title != news.title {
        let s = slugify(&title);
        if s.is_empty() { news.cached_slug.clone() } else { s }
    } else {
        news.cached_slug.clone()
    };

    let nid = news.id;
    Paragraph::query()
        .filter(Paragraph::news_id.eq(nid))
        .delete()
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

    if let Some(links_obj) = extract_nested(&input, "news", "links_attributes").and_then(Value::as_object) {
        for (_k, lv) in links_obj {
            let link_id = lv.get("id").and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).map(|n| n as i32);
            let l_title = lv.get("title").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            let l_url_raw = lv.get("url").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            let l_lang = lv.get("lang").and_then(Value::as_str).unwrap_or("fr").to_owned();
            if l_url_raw.is_empty() {
                if let Some(lid) = link_id {
                    Link::query().filter(Link::id.eq(lid) & Link::news_id.eq(nid)).delete().await?;
                }
                continue;
            }
            if let Some(norm) = UriValidator::before_validation(Some(&l_url_raw), None) {
                let final_url = UriValidator::after_validation(Some(&norm)).unwrap_or(norm);
                if let Some(lid) = link_id {
                    db::query!("UPDATE links SET title = {l_title}, url = {final_url}, lang = {l_lang} WHERE id = {lid} AND news_id = {nid}")
                        .update()
                        .await?;
                    let _ = redis::set(Link::url_redis_key(lid), &final_url).await;
                } else if !l_title.is_empty() {
                    let created = Link::create()
                        .news_id(nid)
                        .title(l_title)
                        .url(final_url.clone())
                        .lang(l_lang)
                        .await?;
                    let _ = redis::set(Link::url_redis_key(created.id), &final_url).await;
                }
            }
        }
    }

    let body_html = pipeline::wikify_ndm(
        &pipeline::render_async(&wiki_body, &PipelineContext::default()).await,
    );
    let second_html = pipeline::wikify_ndm(
        &pipeline::render_async(&wiki_second_part, &PipelineContext::with_toc()).await,
    );
    let now = Timestamp::now();
    db::query!(
        "UPDATE news SET title = {title}, cached_slug = {new_slug}, section_id = {section_id}, body = {body_html}, second_part = {second_html}, updated_at = {now} WHERE id = {nid}"
    )
    .update()
    .await?;

    news.title = title;
    news.cached_slug = new_slug;
    news.section_id = section_id;
    news.body = Some(body_html);
    news.second_part = Some(second_html);

    create_news_version(&news, auth_acc.account.user_id, &wiki_body, &wiki_second_part).await?;
    let _ = redis::del(news.lock_key()).await;

    let ns = if news.is_draft() { "redaction" } else { "moderation" };
    Ok(Redirect::to(format!("/{ns}/news/{}", news.cached_slug)).into_response())
}

pub async fn news_followup(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, true).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    let auth_user = auth_acc.to_account_auth();
    if !auth::can_update(Some(&auth_user), &acl) || !auth::can_followup(Some(&auth_user), &acl) {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    let message = input
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let user_name = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let user_url = auth_acc
        .user
        .as_ref()
        .map(|u| format!("/users/{}", u.cached_slug))
        .unwrap_or_default();
    let msg = format!("<b>Relance\u{00a0}:</b> {message}");
    let _ = post_board_message(BoardType::News, Some(news.id), user_name, &user_url, "", &msg).await;

    Ok(Redirect::to(format!("/redaction/news/{}", news.cached_slug))
        .with("notice", "Courriel de relance envoyé")
        .into_response())
}

pub async fn news_submit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut news) = find_news_by_param(&raw_id, true).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    if !is_news_unlocked(&news).await {
        return Ok(Redirect::to(format!("/redaction/news/{}", news.cached_slug))
            .with(
                "alert",
                "Impossible de soumettre la dépêche car quelqu’un est encore en train de la modifier",
            )
            .into_response());
    }

    sync_news_from_paragraphs(&mut news, auth_acc.account.user_id).await?;
    let now = Timestamp::now();
    let nid = news.id;
    db::query!("UPDATE news SET state = 'candidate', submitted_at = {now}, updated_at = {now} WHERE id = {nid}")
        .update()
        .await?;
    if let Some(ref n) = node {
        let node_id = n.id;
        db::query!("UPDATE nodes SET created_at = {now}, updated_at = {now} WHERE id = {node_id}")
            .update()
            .await?;
    }

    let user_name = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let user_url = auth_acc
        .user
        .as_ref()
        .map(|u| format!("/users/{}", u.cached_slug))
        .unwrap_or_default();
    let _ = post_board_message(
        BoardType::News,
        Some(nid),
        user_name,
        &user_url,
        "",
        "<b>La dépêche a été soumise à la modération.</b>",
    )
    .await;

    Ok(Redirect::to("/redaction")
        .with("notice", "Dépêche soumise à la modération")
        .into_response())
}

pub async fn news_erase(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, true).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    let auth_user = auth_acc.to_account_auth();
    if !auth::can_update(Some(&auth_user), &acl) || !auth::can_erase(Some(&auth_user), &acl) {
        return Ok(error_403());
    }

    let nid = news.id;
    let now = Timestamp::now();
    db::query!("UPDATE news SET state = 'deleted', updated_at = {now} WHERE id = {nid}")
        .update()
        .await?;

    let uname = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
    post_amr_notification(&format!(
        "La dépêche /news/{} a été supprimée en rédaction par {uname} /users/{uslug}",
        news.cached_slug
    ))
    .await;

    Ok(Redirect::to("/redaction")
        .with("notice", "Dépêche effacée")
        .into_response())
}

pub async fn news_urgent(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let _ = redis::sadd(News::URGENT_REDIS_SET, news.id).await;
    let ns = if news.is_draft() { "redaction" } else { "moderation" };
    Ok(Redirect::to(format!("/{ns}/news/{}", news.cached_slug)).into_response())
}

pub async fn news_cancel_urgent(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let _ = redis::srem(News::URGENT_REDIS_SET, news.id).await;
    let ns = if news.is_draft() { "redaction" } else { "moderation" };
    Ok(Redirect::to(format!("/{ns}/news/{}", news.cached_slug)).into_response())
}

// ---------------------------------------------------------------------------
// Links
// ---------------------------------------------------------------------------

pub async fn links_new(Params(raw_news_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_news_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let ctx = build_layout_context(&request).await?;
    let langs = load_langs().await;
    render_view(
        "redaction.links._form",
        &ctx,
        json!({
            "news": { "id": news.id, "slug": news.cached_slug, "cached_slug": news.cached_slug },
            "link": { "persisted": false, "title": "", "url": "", "lang": "fr" },
            "langs": langs,
        }),
    )
}

pub async fn links_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let Some(news_id) = input
        .get("news_id")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .map(|n| n as i32)
    else {
        return Ok(error_404());
    };
    let Some(mut news) = News::find(news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let title = extract_str(&input, "link", "title").unwrap_or_default().trim().to_owned();
    let url_raw = extract_str(&input, "link", "url").unwrap_or_default();
    let lang = extract_str(&input, "link", "lang").unwrap_or_else(|| "fr".to_string());

    let mut errors: Map<String, Value> = Map::new();
    if title.is_empty() {
        errors.insert("title".to_string(), json!(["Un lien doit obligatoirement avoir un titre"]));
    } else if title.chars().count() > Link::MAX_TITLE_LEN {
        errors.insert("title".to_string(), json!(["Le titre du lien est trop long"]));
    }

    let normalized_url = UriValidator::before_validation(Some(&url_raw), None);
    let final_url = match normalized_url.as_deref() {
        None => {
            errors.insert("url".to_string(), json!(["Un lien doit obligatoirement avoir une adresse"]));
            None
        }
        Some(u) if u.chars().count() > Link::MAX_URL_LEN => {
            errors.insert("url".to_string(), json!(["L’adresse est trop longue"]));
            None
        }
        Some(u) if !UriValidator::is_valid(u, Some(&["http", "https", "ftp", "git", "irc"]), "linuxfr.org") => {
            errors.insert("url".to_string(), json!(["L'adresse n'est pas valide"]));
            None
        }
        Some(u) => UriValidator::after_validation(Some(u)),
    };

    if !is_valid_lang(&lang).await {
        errors.insert("lang".to_string(), json!(["La langue du lien doit être définie"]));
    }

    if !errors.is_empty() {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            laravel::http::Json(json!({ "errors": errors })),
        )
            .into_response());
    }

    let url_val = final_url.unwrap_or_default();
    let link = Link::create()
        .news_id(news.id)
        .title(title)
        .url(url_val.clone())
        .lang(lang)
        .await?;
    let _ = redis::set(Link::url_redis_key(link.id), &url_val).await;
    sync_news_from_paragraphs(&mut news, auth_acc.account.user_id).await?;

    let ctx = build_layout_context(&request).await?;
    render_view(
        "redaction.links._button",
        &ctx,
        json!({
            "news": { "id": news.id, "slug": news.cached_slug, "cached_slug": news.cached_slug },
        }),
    )
}

pub async fn links_edit(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(link) = Link::find(id).await? else {
        return Ok(error_404());
    };
    let Some(news) = News::find(link.news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let uid = auth_acc.account.user_id.unwrap_or(auth_acc.account.id);
    if let Some(reorg_locker) = news_locker_name(&news).await {
        return Ok((
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("Désolé, {reorg_locker} est déjà en train de modifier ce lien !"),
        )
            .into_response());
    }
    if let Some(raw) = redis::get(link.lock_key()).await.ok().flatten() {
        if raw.parse::<i32>().ok() != Some(uid) {
            let locker_name = if let Ok(lid) = raw.parse::<i32>() {
                User::find(lid)
                    .await
                    .ok()
                    .flatten()
                    .map(|u| u.display_name().to_owned())
                    .unwrap_or_else(|| "quelqu’un".to_string())
            } else {
                "quelqu’un".to_string()
            };
            return Ok((
                StatusCode::FORBIDDEN,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                format!("Désolé, {locker_name} est déjà en train de modifier ce lien !"),
            )
                .into_response());
        }
    } else {
        let _ = redis::set_ex(
            link.lock_key(),
            uid.to_string(),
            std::time::Duration::from_secs(Link::LOCK_TTL_SECONDS),
        )
        .await;
    }

    let ctx = build_layout_context(&request).await?;
    let langs = load_langs().await;
    render_view(
        "redaction.links._form",
        &ctx,
        json!({
            "news": { "id": news.id, "slug": news.cached_slug, "cached_slug": news.cached_slug },
            "link": {
                "id": link.id,
                "title": link.title,
                "url": link.url,
                "lang": link.lang,
                "persisted": true,
            },
            "langs": langs,
        }),
    )
}

pub async fn links_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut link) = Link::find(id).await? else {
        return Ok(error_404());
    };
    let Some(mut news) = News::find(link.news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "link", "title")
        .unwrap_or_else(|| link.title.clone())
        .trim()
        .to_owned();
    let url_raw = extract_str(&input, "link", "url").unwrap_or_default();
    let lang = extract_str(&input, "link", "lang").unwrap_or_else(|| link.lang.clone());

    let _ = redis::del(link.lock_key()).await;

    if url_raw.trim().is_empty() {
        Link::query().filter(Link::id.eq(link.id)).delete().await?;
        let _ = redis::del(Link::url_redis_key(link.id)).await;
        sync_news_from_paragraphs(&mut news, auth_acc.account.user_id).await?;
        return Ok((StatusCode::OK, "").into_response());
    }

    let mut errors: Map<String, Value> = Map::new();
    if title.is_empty() {
        errors.insert("title".to_string(), json!(["Un lien doit obligatoirement avoir un titre"]));
    } else if title.chars().count() > Link::MAX_TITLE_LEN {
        errors.insert("title".to_string(), json!(["Le titre du lien est trop long"]));
    }
    let final_url = match UriValidator::before_validation(Some(&url_raw), None) {
        Some(u) if u.chars().count() > Link::MAX_URL_LEN => {
            errors.insert("url".to_string(), json!(["L’adresse est trop longue"]));
            None
        }
        Some(u) if !UriValidator::is_valid(&u, Some(&["http", "https", "ftp", "git", "irc"]), "linuxfr.org") => {
            errors.insert("url".to_string(), json!(["L'adresse n'est pas valide"]));
            None
        }
        Some(u) => UriValidator::after_validation(Some(&u)),
        None => None,
    };
    if !is_valid_lang(&lang).await {
        errors.insert("lang".to_string(), json!(["La langue du lien doit être définie"]));
    }
    if !errors.is_empty() {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            laravel::http::Json(json!({ "errors": errors })),
        )
            .into_response());
    }

    let url_val = final_url.unwrap_or_default();
    let lid = link.id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE links SET title = {title}, url = {url_val}, lang = {lang}, updated_at = {now} WHERE id = {lid}"
    )
    .update()
    .await?;
    link.title = title;
    link.url = url_val.clone();
    link.lang = lang;

    let _ = redis::set(Link::url_redis_key(lid), &url_val).await;
    sync_news_from_paragraphs(&mut news, auth_acc.account.user_id).await?;

    let ctx = build_layout_context(&request).await?;
    let link_val = serialize_link_value(&link).await;
    render_view("redaction.links._link", &ctx, json!({ "link": link_val }))
}

pub async fn links_unlock(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(link) = Link::find(id).await? else {
        return Ok(error_404());
    };
    let Some(news) = News::find(link.news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let _ = redis::del(link.lock_key()).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------------------------------------------------------------------------
// Paragraphs
// ---------------------------------------------------------------------------

pub async fn paragraphs_create(
    Params(raw_news_id): Params<String>,
    request: Request,
) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_news_id, false).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let nid = news.id;
    let first_count: Option<i64> = db::query!("SELECT COUNT(*) FROM paragraphs WHERE news_id = {nid} AND second_part = 0")
        .scalar()
        .await?;
    let second_part = first_count.unwrap_or(0) > 0;
    let max_pos: Option<i32> = db::query!("SELECT COALESCE(MAX(position), 0) FROM paragraphs WHERE news_id = {nid}")
        .scalar()
        .await?;
    let next_pos = max_pos.unwrap_or(0) + 1;
    let html = pipeline::render_async(News::DEFAULT_PARAGRAPH, &PipelineContext::default()).await;

    Paragraph::create()
        .news_id(news.id)
        .position(Some(next_pos))
        .second_part(Some(second_part))
        .body(Some(html))
        .wiki_body(Some(News::DEFAULT_PARAGRAPH.to_string()))
        .await?;

    Ok(StatusCode::CREATED.into_response())
}

pub async fn paragraphs_show(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(paragraph) = Paragraph::find(id).await? else {
        return Ok(error_404());
    };
    let Some(news) = News::find(paragraph.news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let ctx = build_layout_context(&request).await?;
    let p_val = serialize_paragraph_value(&paragraph).await;
    render_view(
        "redaction.paragraphs._paragraph",
        &ctx,
        json!({ "paragraph": p_val }),
    )
}

pub async fn paragraphs_edit(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(paragraph) = Paragraph::find(id).await? else {
        return Ok(error_404());
    };
    let Some(news) = News::find(paragraph.news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    if let Some(reorg_locker) = news_locker_name(&news).await {
        return Ok((
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("Désolé, {reorg_locker} est déjà en train de modifier ce paragraphe !"),
        )
            .into_response());
    }

    let uid = auth_acc.account.user_id.unwrap_or(auth_acc.account.id);
    if let Some(raw) = redis::get(paragraph.lock_key()).await.ok().flatten() {
        if raw.parse::<i32>().ok() != Some(uid) {
            let locker_name = raw
                .parse::<i32>()
                .ok()
                .map(|id| async move { User::find(id).await.ok().flatten() });
            let resolved = match locker_name {
                Some(fut) => fut.await.map(|u| u.display_name().to_owned()),
                None => None,
            }
            .unwrap_or_else(|| "quelqu’un".to_string());
            return Ok((
                StatusCode::FORBIDDEN,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                format!("Désolé, {resolved} est déjà en train de modifier ce paragraphe !"),
            )
                .into_response());
        }
    } else {
        let _ = redis::set_ex(
            paragraph.lock_key(),
            uid.to_string(),
            std::time::Duration::from_secs(Paragraph::LOCK_TTL_SECONDS),
        )
        .await;
    }

    let ctx = build_layout_context(&request).await?;
    let p_val = serialize_paragraph_value(&paragraph).await;
    render_view(
        "redaction.paragraphs._form",
        &ctx,
        json!({ "paragraph": p_val }),
    )
}

pub async fn paragraphs_update(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut paragraph) = Paragraph::find(id).await? else {
        return Ok(error_404());
    };
    let Some(mut news) = News::find(paragraph.news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    let wiki_body = extract_str(&input, "paragraph", "wiki_body").unwrap_or_default();
    let _ = redis::del(paragraph.lock_key()).await;

    if wiki_body.trim().is_empty() {
        Paragraph::query().filter(Paragraph::id.eq(paragraph.id)).delete().await?;
        sync_news_from_paragraphs(&mut news, auth_acc.account.user_id).await?;
        if let Some(ref n) = node {
            mark_node_as_read(auth_acc.account.id, n.id).await;
        }
        return Ok((StatusCode::OK, "").into_response());
    }

    let mut sentences = Paragraph::split_body(&wiki_body);
    let first_chunk = sentences
        .first()
        .map(|s| s.trim_end().to_owned())
        .unwrap_or_else(|| wiki_body.trim_end().to_owned());
    let first_html = pipeline::render_async(&first_chunk, &PipelineContext::default()).await;

    let pid = paragraph.id;
    db::query!("UPDATE paragraphs SET wiki_body = {first_chunk}, body = {first_html} WHERE id = {pid}")
        .update()
        .await?;
    paragraph.wiki_body = Some(first_chunk);
    paragraph.body = Some(first_html);

    if sentences.len() > 1 {
        let extra = sentences.drain(1..).collect::<Vec<_>>();
        let base_pos = paragraph.position.unwrap_or(1);
        let shift = extra.len() as i32;
        let nid = news.id;
        db::query!(
            "UPDATE paragraphs SET position = position + {shift} WHERE news_id = {nid} AND position > {base_pos}"
        )
        .update()
        .await?;
        for (offset, chunk) in extra.into_iter().enumerate() {
            let trimmed = chunk.trim_end().to_owned();
            let html = pipeline::render_async(&trimmed, &PipelineContext::default()).await;
            Paragraph::create()
                .news_id(nid)
                .position(Some(base_pos + 1 + offset as i32))
                .second_part(paragraph.second_part)
                .body(Some(html))
                .wiki_body(Some(trimmed))
                .await?;
        }
    }

    sync_news_from_paragraphs(&mut news, auth_acc.account.user_id).await?;
    if let Some(ref n) = node {
        mark_node_as_read(auth_acc.account.id, n.id).await;
    }

    let ctx = build_layout_context(&request).await?;
    let p_val = serialize_paragraph_value(&paragraph).await;
    render_view(
        "redaction.paragraphs._paragraph",
        &ctx,
        json!({ "paragraph": p_val }),
    )
}

pub async fn paragraphs_unlock(Params(id): Params<i32>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(paragraph) = Paragraph::find(id).await? else {
        return Ok(error_404());
    };
    let Some(news) = News::find(paragraph.news_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for_news(news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let _ = redis::del(paragraph.lock_key()).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}
