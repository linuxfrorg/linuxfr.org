use laravel::db;
use laravel::http::{IntoResponse, Json, Redirect, Request, Response, StatusCode, header};
use laravel::redis;
use laravel::routing::{Params, Router};
use laravel::time::Timestamp;
use serde_json::{Value, json};

use crate::controllers::common::{
    AuthenticatedAccount, build_layout_context, error_403, error_404, query_param, render_view,
    require_amr, slugify,
};
use crate::models::{
    Account, BoardMessage, BoardType, FriendlyIdSlug, ImageProxy, LangKeys, Link, Log, News,
    NewsState, NewsVersion, Node, Paragraph, Poll, PollAnswer, PollState, Response as CannedResponse,
    Section, Tag, User,
};
use crate::services::auth::{self, ResourceAcl};
use crate::services::pipeline::{self, PipelineContext};

pub fn register_routes(route: &mut Router) {
    route.get("/moderation", index);

    route.get("/moderation/news", news_index);
    route.get("/moderation/news/{id}", news_show);
    route.get("/moderation/news/{id}/edit", news_edit);
    route.on(
        &[laravel::http::Method::PUT, laravel::http::Method::PATCH],
        "/moderation/news/{id}",
        news_update,
    );
    route.post("/moderation/news/{id}/accept", news_accept);
    route.post("/moderation/news/{id}/refuse", news_refuse);
    route.post("/moderation/news/{id}/rewrite", news_rewrite);
    route.post("/moderation/news/{id}/reset", news_reset);
    route.post("/moderation/news/{id}/ppp", news_ppp);
    route.get("/moderation/news/{id}/vote", news_vote);

    route.get("/moderation/sondages", polls_index);
    route.get("/moderation/sondages/{id}", polls_show);
    route.get("/moderation/sondages/{id}/edit", polls_edit);
    route.on(
        &[laravel::http::Method::PUT, laravel::http::Method::PATCH],
        "/moderation/sondages/{id}",
        polls_update,
    );
    route.post("/moderation/sondages/{id}/accept", polls_accept);
    route.post("/moderation/sondages/{id}/refuse", polls_refuse);
    route.post("/moderation/sondages/{id}/ppp", polls_ppp);

    route.post("/moderation/plonk", plonk_create);
    route.post("/moderation/block", block_create);

    route.get("/moderation/images", images_index);
    route.delete("/moderation/images/{id}", images_destroy);

    route.get("/moderation/tags", tags_index);
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn strip_format_suffix(raw: &str) -> (&str, Option<&str>) {
    for ext in ["md", "js", "json"] {
        if let Some(stem) = raw.strip_suffix(&format!(".{ext}")) {
            return (stem, Some(ext));
        }
    }
    (raw, None)
}

async fn find_news_by_param(raw: &str) -> laravel::Result<Option<News>> {
    let (clean, _) = strip_format_suffix(raw);
    if let Ok(id) = clean.parse::<i32>() {
        if let Some(n) = News::find(id).await? {
            return Ok(Some(n));
        }
    }
    if let Some(n) = News::query().filter(News::cached_slug.eq(clean)).first().await? {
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
                return News::find(sid).await;
            }
        }
    }
    Ok(None)
}

async fn find_poll_by_param(raw: &str) -> laravel::Result<Option<Poll>> {
    if let Ok(id) = raw.parse::<i32>() {
        if let Some(p) = Poll::find(id).await? {
            return Ok(Some(p));
        }
    }
    if let Some(p) = Poll::query().filter(Poll::cached_slug.eq(raw)).first().await? {
        return Ok(Some(p));
    }
    if let Some(slug_row) = FriendlyIdSlug::query()
        .filter(FriendlyIdSlug::slug.eq(Some(raw.to_owned())))
        .order_by(FriendlyIdSlug::id.desc())
        .first()
        .await?
    {
        if let (Some(stype), Some(sid)) = (slug_row.sluggable_type, slug_row.sluggable_id) {
            if stype.name() == "Poll" {
                return Poll::find(sid).await;
            }
        }
    }
    Ok(None)
}

async fn find_node_for(content_type: &str, content_id: i32) -> laravel::Result<Option<Node>> {
    let rows: Vec<Node> = db::query!(
        "SELECT * FROM nodes WHERE content_type = {content_type} AND content_id = {content_id} LIMIT 1"
    )
    .select_as::<Node>()
    .await?;
    Ok(rows.into_iter().next())
}

async fn amr_count() -> i64 {
    db::query!("SELECT COUNT(*) FROM accounts WHERE role IN ('admin', 'moderator')")
        .scalar()
        .await
        .unwrap_or(Some(0))
        .unwrap_or(0)
}

async fn news_acl(news: &News, node: Option<&Node>, _account: &Account, already_voted: bool) -> ResourceAcl {
    let total_amr = amr_count().await;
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
        accept_threshold: i32::try_from(News::accept_threshold(total_amr)).unwrap_or(0),
        refuse_threshold: i32::try_from(News::refuse_threshold(total_amr)).unwrap_or(0),
        owner_user_id: node.and_then(|n| n.user_id),
        too_old_for_comments: false,
        already_voted,
        only_edited_by_owner: false,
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
                User::query()
                    .filter(User::cached_slug.eq(slug))
                    .first()
                    .await
                    .ok()
                    .flatten()
                    .map_or_else(|| User::DEFAULT_AVATAR_PATH.to_string(), |u| u.avatar_url(""))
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
    let codes = redis::lrange(LangKeys::LIST_KEY, 0, -1).await.unwrap_or_default();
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

async fn put_paragraphs_together(news: &mut News) -> laravel::Result<(String, String)> {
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
    let wb = first.iter().filter_map(|p| p.wiki_body.as_deref()).collect::<Vec<_>>().join("\n\n");
    let ws = second.iter().filter_map(|p| p.wiki_body.as_deref()).collect::<Vec<_>>().join("\n\n");
    if !wb.trim().is_empty() {
        let html_b = pipeline::wikify_ndm(&pipeline::render_async(&wb, &PipelineContext::default()).await);
        let html_s = if ws.trim().is_empty() {
            String::new()
        } else {
            pipeline::wikify_ndm(&pipeline::render_async(&ws, &PipelineContext::with_toc()).await)
        };
        let nid = news.id;
        db::query!("UPDATE news SET body = {html_b}, second_part = {html_s} WHERE id = {nid}")
            .update()
            .await?;
        news.body = Some(html_b);
        news.second_part = Some(html_s);
    }
    Ok((wb, ws))
}

async fn create_news_version(
    news: &News,
    editor_user_id: Option<i32>,
    wiki_body: &str,
    wiki_second_part: &str,
) -> laravel::Result<()> {
    let section = Section::find(news.section_id).await?;
    let sec_title = section.as_ref().map_or("", |s| s.title.as_str());
    let ver_title = format!("{sec_title} : {}", news.title);
    let links = Link::query().filter(Link::news_id.eq(news.id)).order_by(Link::id.asc()).get().await?;
    let links_txt = links.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n");
    let nid = news.id;
    let max_ver: Option<i32> = db::query!("SELECT COALESCE(MAX(version), 0) FROM news_versions WHERE news_id = {nid}")
        .scalar()
        .await?;
    let next_ver = max_ver.unwrap_or(0) + 1;

    NewsVersion::create()
        .news_id(news.id)
        .user_id(editor_user_id)
        .version(Some(next_ver))
        .title(Some(ver_title))
        .body(Some(wiki_body.to_owned()))
        .second_part(Some(wiki_second_part.to_owned()))
        .links(Some(links_txt))
        .await?;
    Ok(())
}

async fn reset_news_votes(news_id: i32, node_id: Option<i32>) {
    let _ = redis::del(format!("news/{news_id}/pour")).await;
    let _ = redis::del(format!("news/{news_id}/contre")).await;
    if let Some(nid) = node_id {
        if let Ok(mut conn) = redis::default_connection() {
            let pattern = format!("nodes/{nid}/votes/*");
            if let Ok(keys) = redis::client::cmd("KEYS")
                .arg(&pattern)
                .query_async::<Vec<String>>(&mut conn)
                .await
            {
                for k in keys {
                    let _ = redis::del(k).await;
                }
            }
        }
        let _ = db::query!("UPDATE nodes SET score = 0 WHERE id = {nid}").update().await;
    }
}

fn format_sentence(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        2 => format!("{} et {}", items[0], items[1]),
        _ => format!("{}, et {}", items[..items.len() - 1].join(", "), items[items.len() - 1]),
    }
}

async fn hydrate_news_for_moderation(
    news: &News,
    viewer: &AuthenticatedAccount,
) -> laravel::Result<(Value, i64, i64, i64)> {
    let section = Section::find(news.section_id).await?;
    let node = find_node_for("News", news.id).await?;
    let owner = if let Some(uid) = node.as_ref().and_then(|n| n.user_id) {
        User::find(uid).await?
    } else {
        None
    };
    let moderator = if let Some(mid) = news.moderator_id {
        User::find(mid).await?
    } else {
        None
    };

    let links = Link::query().filter(Link::news_id.eq(news.id)).order_by(Link::id.asc()).get().await?;
    let mut link_vals = Vec::with_capacity(links.len());
    for l in &links {
        let hits: i64 = redis::get(Link::hits_redis_key(l.id))
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        link_vals.push(json!({
            "id": l.id,
            "title": l.title,
            "url": l.url,
            "lang": l.lang,
            "nb_clicks": hits,
            "persisted": true,
        }));
    }

    let paragraphs = Paragraph::query()
        .filter(Paragraph::news_id.eq(news.id))
        .order_by(Paragraph::position.asc())
        .get()
        .await?;
    let mut first_part = Vec::new();
    let mut second_part = Vec::new();
    for p in &paragraphs {
        let lock_uid = redis::get(p.lock_key())
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse::<i32>().ok());
        let locked_by_user = if let Some(uid) = lock_uid {
            User::find(uid).await.ok().flatten().map(|u| {
                json!({
                    "id": u.id,
                    "name": u.display_name(),
                    "slug": u.cached_slug,
                    "avatar_url": u.avatar_url(""),
                })
            })
        } else {
            None
        };
        let pv = json!({
            "id": p.id,
            "position": p.position,
            "part": p.part(),
            "body": p.body,
            "wiki_body": p.wiki_body,
            "locked_by_user": locked_by_user,
        });
        if matches!(p.second_part, Some(true)) {
            second_part.push(pv);
        } else {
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
        let avatar_url = User::find(a.id)
            .await
            .ok()
            .flatten()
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

    let mut pour_members: Vec<String> = redis::smembers(format!("news/{}/pour", news.id))
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    pour_members.sort();
    let mut contre_members: Vec<String> = redis::smembers(format!("news/{}/contre", news.id))
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    contre_members.sort();

    let total_amr = amr_count().await;
    let accept_t = News::accept_threshold(total_amr);
    let refuse_t = News::refuse_threshold(total_amr);
    let score = node.as_ref().map_or(0, |n| n.score);

    let already_voted = if let Some(ref n) = node {
        redis::exists(Node::vote_redis_key(n.id, viewer.account.id))
            .await
            .unwrap_or(false)
    } else {
        false
    };
    let acl = news_acl(news, node.as_ref(), &viewer.account, already_voted).await;
    let auth_user = viewer.to_account_auth();
    let ppp_id = redis::get(Node::PPP_REDIS_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse::<i32>().ok());
    let on_ppp = node.as_ref().is_some_and(|n| ppp_id == Some(n.id));
    let urgent = redis::sismember(News::URGENT_REDIS_SET, news.id).await.unwrap_or(false);
    let second_part_toc = news.second_part.as_deref().map(pipeline::toc_for).unwrap_or_default();

    let val = json!({
        "id": news.id,
        "state": news.state.as_str(),
        "published": news.is_published(),
        "refused": matches!(news.state, NewsState::Refused),
        "deleted": matches!(news.state, NewsState::Deleted),
        "title": news.title,
        "slug": news.cached_slug,
        "cached_slug": news.cached_slug,
        "section_id": news.section_id,
        "section": section.map(|s| json!({
            "id": s.id,
            "title": s.title,
            "slug": s.cached_slug,
            "cached_slug": s.cached_slug,
            "image": s.image_path(),
        })),
        "author_name": news.author_name,
        "body": news.body,
        "second_part": news.second_part,
        "second_part_toc": second_part_toc,
        "created_at": news.created_at.map(|t| t.to_string()),
        "updated_at": news.updated_at.map(|t| t.to_string()),
        "node": node.as_ref().map(|n| json!({
            "id": n.id,
            "user_id": n.user_id,
            "public": n.public,
            "cc_licensed": n.cc_licensed,
            "score": n.score,
            "created_at": n.created_at.map(|t| t.to_string()),
        })),
        "user": owner.map(|u| json!({
            "id": u.id,
            "name": u.display_name(),
            "slug": u.cached_slug,
            "cached_slug": u.cached_slug,
            "avatar_url": u.avatar_url(""),
        })),
        "moderator": moderator.map(|u| json!({
            "id": u.id,
            "name": u.display_name(),
            "slug": u.cached_slug,
            "cached_slug": u.cached_slug,
        })),
        "links": link_vals,
        "paragraphs": first_part.iter().chain(second_part.iter()).cloned().collect::<Vec<_>>(),
        "paragraphs_in_first_part": first_part,
        "paragraphs_in_second_part": second_part,
        "versions": version_vals,
        "attendees": attendees_vals,
        "edited_by": edited_by_vals,
        "nb_editors": (attendees_raw.len().saturating_sub(1)),
        "voters_for": format_sentence(&pour_members),
        "voters_against": format_sentence(&contre_members),
        "nb_voters_for": pour_members.len(),
        "nb_voters_against": contre_members.len(),
        "acceptable": News::is_acceptable(score, total_amr),
        "refusable": News::is_refusable(score, total_amr),
        "can_vote": auth::can_vote(Some(&auth_user), &acl),
        "can_accept": auth::can_accept(Some(&auth_user), &acl),
        "can_refuse": auth::can_refuse(Some(&auth_user), &acl),
        "can_ppp": auth::can_ppp(Some(&auth_user), &acl),
        "can_reassign": auth::can_reassign(Some(&auth_user), &acl),
        "on_ppp": on_ppp,
        "urgent": urgent,
    });

    Ok((val, total_amr, accept_t, refuse_t))
}

async fn hydrate_poll(poll: &Poll, account: &Account) -> laravel::Result<Value> {
    let node = find_node_for("Poll", poll.id).await?;
    let answers = PollAnswer::query()
        .filter(PollAnswer::poll_id.eq(poll.id))
        .order_by(PollAnswer::position.asc())
        .get()
        .await?;
    let total_votes: i64 = answers.iter().map(|a| i64::from(a.votes)).sum();
    let answer_vals: Vec<Value> = answers
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "answer": a.answer,
                "votes": a.votes,
                "percent": a.percent(total_votes),
                "percent_formatted": a.percent_formatted(total_votes),
            })
        })
        .collect();

    Ok(json!({
        "id": poll.id,
        "state": format!("{:?}", poll.state).to_ascii_lowercase(),
        "draft": matches!(poll.state, PollState::Draft),
        "title": poll.title,
        "slug": poll.cached_slug,
        "cached_slug": poll.cached_slug,
        "wiki_explanations": poll.wiki_explanations,
        "explanations": poll.explanations,
        "created_at": poll.created_at.map(|t| t.to_string()),
        "total_votes": total_votes,
        "answers": answer_vals,
        "node": node.map(|n| json!({
            "id": n.id,
            "public": n.public,
            "score": n.score,
            "comments_count": n.comments_count,
            "created_at": n.created_at.map(|t| t.to_string()),
        })),
        "can_update": account.is_amr(),
    }))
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

fn pluralize_jour(n: i32) -> String {
    if n == 1 {
        "1 jour".to_string()
    } else {
        format!("{n} jours")
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_amr(&request).await {
        return Ok(redir.into_response());
    }
    Ok(Redirect::to("/moderation/news").into_response())
}

pub async fn news_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_amr(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Modération".to_string(), "LinuxFr.org".to_string()];

    let candidates = News::query()
        .filter(News::state.eq(NewsState::Candidate))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let mut news_vals = Vec::with_capacity(candidates.len());
    for c in &candidates {
        let v_for = redis::smembers(format!("news/{}/pour", c.id))
            .await
            .map(|s| s.len())
            .unwrap_or(0);
        let v_against = redis::smembers(format!("news/{}/contre", c.id))
            .await
            .map(|s| s.len())
            .unwrap_or(0);
        news_vals.push(json!({
            "id": c.id,
            "title": c.title,
            "slug": c.cached_slug,
            "cached_slug": c.cached_slug,
            "nb_voters_for": v_for,
            "nb_voters_against": v_against,
        }));
    }

    let drafts_raw = News::query()
        .filter(News::state.eq(NewsState::Draft))
        .order_by(News::updated_at.desc())
        .get()
        .await?;
    let drafts: Vec<Value> = drafts_raw
        .into_iter()
        .map(|d| json!({ "id": d.id, "title": d.title, "slug": d.cached_slug, "cached_slug": d.cached_slug }))
        .collect();

    let refused_raw = News::query()
        .filter(News::state.eq(NewsState::Refused))
        .order_by(News::updated_at.desc())
        .limit(15)
        .get()
        .await?;
    let refused: Vec<Value> = refused_raw
        .into_iter()
        .map(|r| json!({ "id": r.id, "title": r.title, "slug": r.cached_slug, "cached_slug": r.cached_slug }))
        .collect();

    let polls_raw = Poll::query()
        .filter(Poll::state.eq(PollState::Draft))
        .order_by(Poll::id.desc())
        .get()
        .await?;
    let polls: Vec<Value> = polls_raw
        .into_iter()
        .map(|p| json!({ "id": p.id, "title": p.title, "slug": p.cached_slug, "cached_slug": p.cached_slug }))
        .collect();

    let boards = load_board_messages(BoardType::Amr, None, 0).await;

    render_view(
        "moderation.news.index",
        &ctx,
        json!({
            "news": news_vals,
            "drafts": drafts,
            "refused": refused,
            "polls": polls,
            "boards": boards,
            "board_object_type": "AMR",
            "board_object_id": "",
            "board_chan": "amr",
        }),
    )
}

pub async fn news_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let (clean_id, ext) = strip_format_suffix(&raw_id);
    let Some(news) = find_news_by_param(clean_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_view(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    if ext == Some("md") || query_param(&request, "format").as_deref() == Some("md") {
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
            first.iter().filter_map(|p| p.wiki_body.as_deref()).collect::<Vec<_>>().join("\n\n"),
            second.iter().filter_map(|p| p.wiki_body.as_deref()).collect::<Vec<_>>().join("\n\n"),
        );
        return Ok((
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            md,
        )
            .into_response());
    }

    if clean_id != news.cached_slug {
        return Ok(Redirect::to(format!("/moderation/news/{}", news.cached_slug))
            .status(StatusCode::MOVED_PERMANENTLY)
            .into_response());
    }

    if let Some(ref n) = node {
        mark_node_as_read(auth_acc.account.id, n.id).await;
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![news.title.clone(), "LinuxFr.org".to_string()];
    if matches!(news.state, NewsState::Deleted) {
        ctx.flash.insert(
            "alert".to_string(),
            "Attention, cette dépêche a été supprimée et n’est visible que par l’équipe de modération".to_string(),
        );
    } else if matches!(news.state, NewsState::Refused) {
        ctx.flash.insert(
            "alert".to_string(),
            "Attention, cette dépêche a été refusée et n’est visible que par l’équipe de modération".to_string(),
        );
    }

    let (news_val, total_amr, accept_t, refuse_t) = hydrate_news_for_moderation(&news, &auth_acc).await?;
    let boards = load_board_messages(BoardType::News, Some(news.id), 0).await;
    let sections = Section::published().await?;
    let langs = load_langs().await;

    let mut resp = render_view(
        "moderation.news.show",
        &ctx,
        json!({
            "news": news_val,
            "boards": boards,
            "sections_published": sections,
            "langs": langs,
            "amr_count": total_amr,
            "accept_threshold": accept_t,
            "refuse_threshold": refuse_t,
            "board_object_type": "News",
            "board_object_id": news.id,
            "board_chan": format!("news/{}", news.id),
        }),
    )?;
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-store, must-revalidate, max-age=0"),
    );
    Ok(resp)
}

pub async fn news_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let ctx = build_layout_context(&request).await?;
    let sections = Section::published().await?;
    let (news_val, _, _, _) = hydrate_news_for_moderation(&news, &auth_acc).await?;
    render_view(
        "moderation.news._form",
        &ctx,
        json!({ "news": news_val, "sections_published": sections }),
    )
}

pub async fn news_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_update(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let is_xhr = request.ajax();
    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "news", "title")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| news.title.clone());
    let section_id = extract_i32(&input, "news", "section_id").unwrap_or(news.section_id);
    let body = extract_str(&input, "news", "body").or_else(|| news.body.clone());
    let second_part = extract_str(&input, "news", "second_part").or_else(|| news.second_part.clone());
    let new_slug = if title != news.title {
        let s = slugify(&title);
        if s.is_empty() { news.cached_slug.clone() } else { s }
    } else {
        news.cached_slug.clone()
    };

    let nid = news.id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE news SET title = {title}, cached_slug = {new_slug}, section_id = {section_id}, body = {body}, second_part = {second_part}, updated_at = {now} WHERE id = {nid}"
    )
    .update()
    .await?;

    news.title = title;
    news.cached_slug = new_slug;
    news.section_id = section_id;
    news.body = body.clone();
    news.second_part = second_part.clone();

    create_news_version(
        &news,
        auth_acc.account.user_id,
        body.as_deref().unwrap_or(""),
        second_part.as_deref().unwrap_or(""),
    )
    .await?;
    if let Some(ref n) = node {
        mark_node_as_read(auth_acc.account.id, n.id).await;
    }

    if is_xhr {
        let ctx = build_layout_context(&request).await?;
        let (news_val, _, _, _) = hydrate_news_for_moderation(&news, &auth_acc).await?;
        render_view("redaction.news._short", &ctx, json!({ "news": news_val }))
    } else {
        let target = if news.is_published() {
            format!("/news/{}", news.cached_slug)
        } else {
            format!("/moderation/news/{}", news.cached_slug)
        };
        Ok(Redirect::to(target).with("notice", "Modification enregistrée").into_response())
    }
}

pub async fn news_accept(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_accept(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let nid = news.id;
    let dp = News::DEFAULT_PARAGRAPH;
    let default_para: Option<i64> = db::query!("SELECT COUNT(*) FROM paragraphs WHERE news_id = {nid} AND wiki_body = {dp}")
        .scalar()
        .await?;
    if default_para.unwrap_or(0) > 0 {
        return Ok(Redirect::to(format!("/moderation/news/{}", news.cached_slug))
            .with(
                "alert",
                "Impossible de publier une dépêche avec le texte par défaut d’un paragraphe",
            )
            .into_response());
    }

    if !is_news_unlocked(&news).await {
        return Ok(Redirect::to(format!("/moderation/news/{}", news.cached_slug))
            .with(
                "alert",
                "Impossible de modérer la dépêche tant que quelqu’un est en train de la modifier",
            )
            .into_response());
    }

    let _ = put_paragraphs_together(&mut news).await?;
    let nid = news.id;
    let mod_uid = auth_acc.account.user_id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE news SET state = 'published', moderator_id = {mod_uid}, updated_at = {now} WHERE id = {nid}"
    )
    .update()
    .await?;

    if let Some(ref n) = node {
        let node_id = n.id;
        db::query!("UPDATE nodes SET public = 1, created_at = {now}, updated_at = {now} WHERE id = {node_id}")
            .update()
            .await?;
        let _ = Node::recompute_interest_in_db(node_id, 2).await;
    }

    if let Some(mut author_acc) = Account::query()
        .filter(Account::email.eq(&news.author_email))
        .first()
        .await?
    {
        if author_acc.is_active_for_authentication() {
            author_acc.apply_karma(50);
            let aid = author_acc.id;
            let k = author_acc.karma;
            let min_k = author_acc.min_karma;
            let max_k = author_acc.max_karma;
            db::query!("UPDATE accounts SET karma = {k}, min_karma = {min_k}, max_karma = {max_k} WHERE id = {aid}")
                .update()
                .await?;
        }
    }

    let _ = redis::srem(News::URGENT_REDIS_SET, nid).await;
    if let Some(diary_id_raw) = redis::get(format!("convert/{nid}")).await.ok().flatten() {
        if let Ok(diary_id) = diary_id_raw.parse::<i32>() {
            let _ = db::query!("UPDATE diaries SET converted_news_id = {nid} WHERE id = {diary_id}")
                .update()
                .await;
        }
    }

    let _ = post_board_message(
        BoardType::News,
        Some(nid),
        News::MODERATION_TEAM,
        "",
        "",
        "<b>La dépêche a été publiée.</b>",
    )
    .await;

    Ok(Redirect::to(format!("/news/{}", news.cached_slug))
        .with("alert", "Dépêche acceptée")
        .into_response())
}

pub async fn news_refuse(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(mut news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_refuse(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    if let Some(msg) = input.get("message").and_then(Value::as_str) {
        let _ = put_paragraphs_together(&mut news).await?;
        let nid = news.id;
        let mod_uid = auth_acc.account.user_id;
        let now = Timestamp::now();
        db::query!(
            "UPDATE news SET state = 'refused', moderator_id = {mod_uid}, updated_at = {now} WHERE id = {nid}"
        )
        .update()
        .await?;
        let _ = redis::srem(News::URGENT_REDIS_SET, nid).await;
        let _ = post_board_message(
            BoardType::News,
            Some(nid),
            News::MODERATION_TEAM,
            "",
            "",
            "<b>La dépêche a été refusée.</b>",
        )
        .await;
        let uname = auth_acc
            .user
            .as_ref()
            .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
        let uslug = auth_acc
            .user
            .as_ref()
            .map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
        let _ = msg;
        post_amr_notification(&format!(
            "La dépêche /news/{} a été refusée par {uname} /users/{uslug}",
            news.cached_slug
        ))
        .await;
        return Ok(Redirect::to("/").into_response());
    }

    if !is_news_unlocked(&news).await {
        return Ok(Redirect::to(format!("/moderation/news/{}", news.cached_slug))
            .with(
                "alert",
                "Impossible de modérer la dépêche tant que quelqu’un est train de la modifier",
            )
            .into_response());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Refuser une dépêche".to_string(), "LinuxFr.org".to_string()];
    let responses = CannedResponse::query().order_by(CannedResponse::id.asc()).get().await?;
    let boards = load_board_messages(BoardType::News, Some(news.id), 0).await;

    render_view(
        "moderation.news.refuse",
        &ctx,
        json!({
            "news": { "id": news.id, "title": news.title, "slug": news.cached_slug, "cached_slug": news.cached_slug },
            "responses": responses,
            "boards": boards,
            "board_object_type": "News",
            "board_object_id": news.id,
        }),
    )
}

pub async fn news_rewrite(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_rewrite(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    if !is_news_unlocked(&news).await {
        return Ok(Redirect::to(format!("/moderation/news/{}", news.cached_slug))
            .with(
                "alert",
                "Impossible de modérer la dépêche tant que quelqu’un est en train de la modifier",
            )
            .into_response());
    }

    reset_news_votes(news.id, node.as_ref().map(|n| n.id)).await;
    let nid = news.id;
    let mod_uid = auth_acc.account.user_id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE news SET state = 'draft', moderator_id = {mod_uid}, updated_at = {now} WHERE id = {nid}"
    )
    .update()
    .await?;

    let _ = post_board_message(
        BoardType::News,
        Some(nid),
        News::MODERATION_TEAM,
        "",
        "",
        "<b>La dépêche a été retournée en rédaction.</b>",
    )
    .await;

    Ok(Redirect::to(format!("/redaction/news/{}", news.cached_slug))
        .with("alert", "Dépêche renvoyée en rédaction")
        .into_response())
}

pub async fn news_reset(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_reset(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    reset_news_votes(news.id, node.as_ref().map(|n| n.id)).await;
    let uname = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
    post_amr_notification(&format!(
        "Sur la dépêche /news/{} les votes ont été remis à zéro par {uname} /users/{uslug}",
        news.cached_slug
    ))
    .await;

    Ok(Redirect::to(format!("/moderation/news/{}", news.cached_slug))
        .with("notice", "Votes remis à zéro")
        .into_response())
}

pub async fn news_ppp(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    let acl = news_acl(&news, node.as_ref(), &auth_acc.account, false).await;
    if !auth::can_ppp(Some(&auth_acc.to_account_auth()), &acl) {
        return Ok(error_403());
    }

    if let Some(ref n) = node {
        let _ = redis::set(Node::PPP_REDIS_KEY, n.id).await;
    }
    let uname = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc
        .user
        .as_ref()
        .map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
    post_amr_notification(&format!(
        "La dépêche /news/{} a été mise à la une par {uname} /users/{uslug}",
        news.cached_slug
    ))
    .await;

    Ok(Redirect::to(format!("/moderation/news/{}", news.cached_slug))
        .with("notice", "Cette dépêche est maintenant affichée en phare")
        .into_response())
}

pub async fn news_vote(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(news) = find_news_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let node = find_node_for("News", news.id).await?;
    if let Some(ref n) = node {
        mark_node_as_read(auth_acc.account.id, n.id).await;
    }

    let ctx = build_layout_context(&request).await?;
    let (news_val, total_amr, accept_t, refuse_t) = hydrate_news_for_moderation(&news, &auth_acc).await?;
    render_view(
        "moderation.news._vote",
        &ctx,
        json!({
            "news": news_val,
            "amr_count": total_amr,
            "accept_threshold": accept_t,
            "refuse_threshold": refuse_t,
        }),
    )
}

// ---------------------------------------------------------------------------
// Polls moderation
// ---------------------------------------------------------------------------

pub async fn polls_index(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Nouveaux sondages".to_string(), "LinuxFr.org".to_string()];

    let raw = Poll::query()
        .filter(Poll::state.eq(PollState::Draft))
        .order_by(Poll::id.desc())
        .get()
        .await?;
    let mut polls = Vec::with_capacity(raw.len());
    for p in &raw {
        polls.push(hydrate_poll(p, &auth_acc.account).await?);
    }

    render_view("moderation.polls.index", &ctx, json!({ "polls": polls }))
}

pub async fn polls_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(poll) = find_poll_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !poll.viewable_by(Some(&auth_acc.account)) {
        return Ok(error_403());
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec![poll.title.clone(), "LinuxFr.org".to_string()];
    if matches!(poll.state, PollState::Deleted) {
        ctx.flash.insert(
            "alert".to_string(),
            "Attention, ce sondage a été supprimé et n’est visible que par l’équipe de modération".to_string(),
        );
    } else if matches!(poll.state, PollState::Refused) {
        ctx.flash.insert(
            "alert".to_string(),
            "Attention, ce sondage a été refusé et n’est visible que par l’équipe de modération".to_string(),
        );
    }
    let poll_val = hydrate_poll(&poll, &auth_acc.account).await?;
    render_view("moderation.polls.show", &ctx, json!({ "poll": poll_val }))
}

pub async fn polls_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(poll) = find_poll_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !auth_acc.account.is_amr() {
        return Ok(error_403());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Éditer un sondage".to_string(), "LinuxFr.org".to_string()];
    let poll_val = hydrate_poll(&poll, &auth_acc.account).await?;
    render_view("moderation.polls.edit", &ctx, json!({ "poll": poll_val }))
}

pub async fn polls_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(poll) = find_poll_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !auth_acc.account.is_amr() {
        return Ok(error_403());
    }

    let input: Value = request.parse().unwrap_or(Value::Null);
    let title = extract_str(&input, "poll", "title")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| poll.title.clone());
    let wiki_explanations = extract_str(&input, "poll", "wiki_explanations");
    let explanations = match wiki_explanations.as_deref() {
        Some(w) if !w.trim().is_empty() => Some(pipeline::render_async(w, &PipelineContext::default()).await),
        _ => poll.explanations.clone(),
    };
    let new_slug = if title != poll.title {
        let s = slugify(&title);
        if s.is_empty() { poll.cached_slug.clone() } else { s }
    } else {
        poll.cached_slug.clone()
    };

    if title.chars().count() > Poll::MAX_TITLE_LEN {
        let mut ctx = build_layout_context(&request).await?;
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce sondage".to_string());
        let poll_val = hydrate_poll(&poll, &auth_acc.account).await?;
        return render_view("moderation.polls.edit", &ctx, json!({ "poll": poll_val }));
    }

    let pid = poll.id;
    let now = Timestamp::now();
    db::query!(
        "UPDATE polls SET title = {title}, cached_slug = {new_slug}, wiki_explanations = {wiki_explanations}, explanations = {explanations}, updated_at = {now} WHERE id = {pid}"
    )
    .update()
    .await?;

    if let Some(answers_obj) = extract_nested(&input, "poll", "answers_attributes").and_then(Value::as_object) {
        let mut entries: Vec<(i32, &Value)> = answers_obj
            .iter()
            .map(|(k, v)| (k.parse::<i32>().unwrap_or(0), v))
            .collect();
        entries.sort_by_key(|(idx, _)| *idx);

        for (pos, (_idx, av)) in entries.into_iter().enumerate() {
            let aid = av
                .get("id")
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .map(|n| n as i32);
            let ans_text = av.get("answer").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            if ans_text.is_empty() {
                if let Some(id_val) = aid {
                    let _ = PollAnswer::query()
                        .filter(PollAnswer::id.eq(id_val) & PollAnswer::poll_id.eq(pid))
                        .delete()
                        .await;
                }
                continue;
            }
            if let Some(id_val) = aid {
                let _ = db::query!(
                    "UPDATE poll_answers SET answer = {ans_text}, updated_at = {now} WHERE id = {id_val} AND poll_id = {pid}"
                )
                .update()
                .await;
            } else {
                let _ = PollAnswer::create()
                    .poll_id(pid)
                    .answer(ans_text)
                    .position(Some(pos as i32 + 1))
                    .await;
            }
        }
    }

    Ok(Redirect::to(format!("/moderation/sondages/{new_slug}"))
        .with("notice", "Modification enregistrée")
        .into_response())
}

pub async fn polls_accept(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(poll) = find_poll_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !auth_acc.account.is_amr() {
        return Ok(error_403());
    }

    let pid = poll.id;
    let now = Timestamp::now();
    // Archive any currently published polls
    db::query!("UPDATE polls SET state = 'archived', updated_at = {now} WHERE state = 'published' AND id != {pid}")
        .update()
        .await?;
    db::query!("UPDATE polls SET state = 'published', updated_at = {now} WHERE id = {pid}")
        .update()
        .await?;

    if let Some(node) = find_node_for("Poll", pid).await? {
        let nid = node.id;
        db::query!("UPDATE nodes SET public = 1, created_at = {now}, updated_at = {now} WHERE id = {nid}")
            .update()
            .await?;
        let _ = Node::recompute_interest_in_db(nid, Poll::INTEREST_COEFFICIENT).await;
    }

    let uname = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
    post_amr_notification(&format!(
        "Le sondage /sondages/{} a été accepté par {uname} /users/{uslug}",
        poll.cached_slug
    ))
    .await;

    Ok(Redirect::to(format!("/sondages/{}", poll.cached_slug))
        .with("notice", "Sondage accepté")
        .into_response())
}

pub async fn polls_refuse(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(poll) = find_poll_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !auth_acc.account.is_amr() {
        return Ok(error_403());
    }

    let pid = poll.id;
    let now = Timestamp::now();
    db::query!("UPDATE polls SET state = 'refused', updated_at = {now} WHERE id = {pid}")
        .update()
        .await?;

    let uname = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
    post_amr_notification(&format!(
        "Le sondage /sondages/{} a été refusé par {uname} /users/{uslug}",
        poll.cached_slug
    ))
    .await;

    Ok(Redirect::to("/moderation/sondages")
        .with("notice", "Sondage refusé")
        .into_response())
}

pub async fn polls_ppp(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(poll) = find_poll_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !auth_acc.account.is_amr() {
        return Ok(error_403());
    }

    if let Some(node) = find_node_for("Poll", poll.id).await? {
        let _ = redis::set(Node::PPP_REDIS_KEY, node.id).await;
    }

    let uname = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
    post_amr_notification(&format!(
        "Le sondage /sondages/{} a été mis en une par {uname} /users/{uslug}",
        poll.cached_slug
    ))
    .await;

    Ok(Redirect::to("/")
        .with("notice", "Le sondage a bien été mis en phare")
        .into_response())
}

// ---------------------------------------------------------------------------
// Plonk / Block / Images / Tags
// ---------------------------------------------------------------------------

pub async fn plonk_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let nb_days = input
        .get("nb_days")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(2) as i32;
    let Some(account_id) = input
        .get("account_id")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .map(|n| n as i32)
    else {
        return Ok(error_404());
    };
    let Some(account) = Account::find(account_id).await? else {
        return Ok(error_404());
    };

    let key = format!("plonk/{}", account.id);
    let mod_uid = auth_acc.account.user_id;
    let uname = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());

    let notice = if nb_days > 0 {
        let secs = u64::try_from(i64::from(nb_days) * 86_400).unwrap_or(86_400);
        let _ = redis::set_ex(&key, "1", std::time::Duration::from_secs(secs)).await;
        let dur = pluralize_jour(nb_days);
        let _ = Log::create()
            .account_id(account.id)
            .user_id(mod_uid)
            .description(Some(format!("Interdiction de tribune pendant {dur}")))
            .await;
        post_amr_notification(&format!(
            "Le compte {} /users/{} a été privé de tribune pendant {dur} par {uname} /users/{uslug}",
            account.login, account.login
        ))
        .await;
        format!("{} a été privé de tribune pendant {dur}", account.login)
    } else {
        let _ = redis::del(&key).await;
        let _ = Log::create()
            .account_id(account.id)
            .user_id(mod_uid)
            .description(Some("Réautorisation sur la tribune".to_string()))
            .await;
        post_amr_notification(&format!(
            "Le compte {} /users/{} a été réautorisé sur la tribune par {uname} /users/{uslug}",
            account.login, account.login
        ))
        .await;
        format!("{} a été réautorisé sur la tribune", account.login)
    };

    Ok(Json(json!({ "notice": notice })).into_response())
}

pub async fn block_create(request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let input: Value = request.parse().unwrap_or(Value::Null);
    let nb_days = input
        .get("nb_days")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(2) as i32;
    let Some(account_id) = input
        .get("account_id")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .map(|n| n as i32)
    else {
        return Ok(error_404());
    };
    let Some(account) = Account::find(account_id).await? else {
        return Ok(error_404());
    };

    let key = format!("block/{}", account.id);
    let mod_uid = auth_acc.account.user_id;
    let uname = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.display_name());
    let uslug = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());

    let notice = if nb_days > 0 {
        let secs = u64::try_from(i64::from(nb_days) * 86_400).unwrap_or(86_400);
        let _ = redis::set_ex(&key, "1", std::time::Duration::from_secs(secs)).await;
        let dur = pluralize_jour(nb_days);
        let _ = Log::create()
            .account_id(account.id)
            .user_id(mod_uid)
            .description(Some(format!("Interdiction de poster des commentaires pendant {dur}")))
            .await;
        post_amr_notification(&format!(
            "Les commentaires de {} /users/{} ont été bloqués pendant {dur} par {uname} /users/{uslug}",
            account.login, account.login
        ))
        .await;
        format!("Les commentaires de {} sont bloqués pendant {dur}", account.login)
    } else {
        let _ = redis::del(&key).await;
        let _ = Log::create()
            .account_id(account.id)
            .user_id(mod_uid)
            .description(Some("Réautorisation de poster des commentaires".to_string()))
            .await;
        post_amr_notification(&format!(
            "Les commentaires de {} /users/{} ont été débloqués par {uname} /users/{uslug}",
            account.login, account.login
        ))
        .await;
        format!("Les commentaires de {} sont débloqués", account.login)
    };

    Ok(Json(json!({ "notice": notice })).into_response())
}

pub async fn images_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_amr(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Images externes les plus récentes".to_string(), "LinuxFr.org".to_string()];

    let links = redis::lrange(ImageProxy::LATEST_KEY, 0, 20)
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
        let proxy = ImageProxy {
            link: l.clone(),
            title: l.clone(),
            alt_text: l.clone(),
            blocked,
        };
        let src = proxy.src("img", "https://img.linuxfr.org", "linuxfr.org", "img.linuxfr.org");
        let html = format!("<img src=\"{src}\" alt=\"{l}\" title=\"{l}\" />");
        images.push(json!({
            "link": l,
            "blocked": blocked,
            "encoded_link": proxy.encoded_link(),
            "html": html,
        }));
    }

    render_view("moderation.images.index", &ctx, json!({ "images": images }))
}

pub async fn images_destroy(Params(encoded_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth_acc = match require_amr(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    if !encoded_id.trim().is_empty() {
        if let Some(link) = ImageProxy::decoded_link(&encoded_id) {
            let added = redis::hset(format!("img/{link}"), "status", "Blocked")
                .await
                .unwrap_or(0);
            if added > 0 {
                let _ = redis::lpush(ImageProxy::BLOCKED_KEY, &link).await;
            }
            let uname = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.display_name());
            let uslug = auth_acc.user.as_ref().map_or(auth_acc.account.login.as_str(), |u| u.cached_slug.as_str());
            post_amr_notification(&format!(
                "Une image récente de /moderation/images a été bloquée par {uname} /users/{uslug}"
            ))
            .await;
        }
    }
    Ok(Redirect::to("/moderation/images").into_response())
}

pub async fn tags_index(request: Request) -> laravel::Result<Response> {
    if let Err(redir) = require_amr(&request).await {
        return Ok(redir.into_response());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Étiquettes publiques".to_string(), "LinuxFr.org".to_string()];
    let tags = Tag::public_tags(0, 500).await?;
    render_view("moderation.tags.index", &ctx, json!({ "tags": tags }))
}
