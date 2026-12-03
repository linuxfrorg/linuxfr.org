use std::collections::BTreeMap;

use laravel::db;
use laravel::http::{IntoResponse, Json, Method, Redirect, Request, Response, StatusCode, header};
use laravel::redis;
use laravel::redis::client::AsyncCommands as _;
use laravel::routing::{Params, Router};
use laravel::time::{Timestamp, tz::TimeZone};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::controllers::common::{
    AuthenticatedAccount, PaginationData, VALID_ORDERS, build_layout_context, current_account,
    error_403, error_404, not_enough_karma, page_param, query_param, render_format, render_view,
    require_account, slugify, valid_order,
};
use crate::controllers::public::{
    apply_tags_to_node, build_render_item, find_node_for_content, format_poll_answer,
    hydrate_nodes_for_view, load_comment_threads_json, mark_node_read, parse_form_input,
    push_amr_board_notification, query_public_nodes, redirect_back, request_wants_atom,
    request_wants_md, resolve_friendly_id, strip_format, unique_slug, user_to_json, wants_json,
};
use crate::models::{
    Account, BoardMessage, BoardType, Category, Comment, Forum, ForumState, News, NewsState, Node,
    Poll, PollAnswer, PollState, Post, Section, Tracker, TrackerState, User, WikiPage, WikiVersion,
};
use crate::services::diff::diff_wiki_version;
use crate::services::pipeline::{self, PipelineContext};
use crate::services::truncator::lf_truncate;

const PER_PAGE: i64 = 15;
const TRACKER_PER_PAGE: i64 = 100;

// =============================================================================
// Route registration
// =============================================================================

pub fn register_routes(route: &mut Router) {
    // Forums & Posts
    route.get("/forums", forums_index);
    route.get("/forums.atom", forums_index_atom);
    route.get("/forums/{id}", forums_show);
    route.get("/posts/nouveau", posts_new);
    route.post("/posts", posts_create);
    route.get("/forums/{forum_id}/posts", posts_index);
    route.get("/forums/{forum_id}/posts/nouveau", posts_new);
    route.post("/forums/{forum_id}/posts", posts_create);
    route.get("/forums/{forum_id}/posts/{id}", posts_show);
    route.get("/forums/{forum_id}/posts/{id}/modifier", posts_edit);
    route.on(&[Method::PUT, Method::PATCH], "/forums/{forum_id}/posts/{id}", posts_update);
    route.delete("/forums/{forum_id}/posts/{id}", posts_destroy);

    // Polls ("/sondages")
    route.get("/sondages", polls_index);
    route.get("/sondages.atom", polls_index_atom);
    route.get("/sondages/nouveau", polls_new);
    route.post("/sondages", polls_create);
    route.get("/sondages/{id}", polls_show);
    route.post("/sondages/{id}/vote", polls_vote);

    // Trackers ("/suivi")
    route.get("/suivi", trackers_index);
    route.get("/suivi.atom", trackers_index_atom);
    route.get("/suivi/comments.atom", trackers_comments_atom);
    route.get("/suivi/nouveau", trackers_new);
    route.post("/suivi", trackers_create);
    route.get("/suivi/{id}", trackers_show);
    route.get("/suivi/{id}/modifier", trackers_edit);
    route.on(&[Method::PUT, Method::PATCH], "/suivi/{id}", trackers_update);
    route.delete("/suivi/{id}", trackers_destroy);

    // Wiki ("/wiki")
    route.get("/wiki", wiki_index);
    route.get("/wiki.atom", wiki_index_atom);
    route.get("/wiki/pages", wiki_pages_list);
    route.get("/wiki/modifications", wiki_changes);
    route.get("/wiki/modifications.atom", wiki_changes_atom);
    route.get("/wiki/nouveau", wiki_new);
    route.post("/wiki", wiki_create);
    route.get("/wiki/{id}", wiki_show);
    route.get("/wiki/{id}/modifier", wiki_edit);
    route.on(&[Method::PUT, Method::PATCH], "/wiki/{id}", wiki_update);
    route.delete("/wiki/{id}", wiki_destroy);
    route.get("/wiki/{id}/revisions/{revision}", wiki_revision);

    // Boards ("/board")
    route.get("/board", boards_show);
    route.get("/board/index", boards_show);
    route.get("/board/index.xml", boards_show_xml);
    route.get("/board/index.tsv", boards_show_tsv);
    route.post("/board", boards_create);

    // Dashboard ("/tableau-de-bord")
    route.get("/tableau-de-bord", dashboard_index);
    route.get("/tableau-de-bord/reponses", dashboard_answers);
}

// =============================================================================
// Shared community lookups & serializers
// =============================================================================

async fn find_forum_by_param(raw: &str) -> laravel::Result<Option<Forum>> {
    if let Some(f) = Forum::query().filter(Forum::cached_slug.eq(raw)).first().await? {
        return Ok(Some(f));
    }
    if let Some(id) = resolve_friendly_id("Forum", raw).await? {
        return Forum::find(id).await;
    }
    Ok(None)
}

async fn find_post_by_param(forum_id: Option<i32>, raw: &str) -> laravel::Result<Option<Post>> {
    if let Some(fid) = forum_id {
        if let Some(p) = Post::query()
            .filter(Post::forum_id.eq(fid) & Post::cached_slug.eq(raw))
            .first()
            .await?
        {
            return Ok(Some(p));
        }
        if let Some(id) = resolve_friendly_id("Post", raw).await? {
            if let Some(p) = Post::find(id).await? {
                if p.forum_id == fid {
                    return Ok(Some(p));
                }
            }
        }
        return Ok(None);
    }
    if let Some(p) = Post::query().filter(Post::cached_slug.eq(raw)).first().await? {
        return Ok(Some(p));
    }
    if let Some(id) = resolve_friendly_id("Post", raw).await? {
        return Post::find(id).await;
    }
    Ok(None)
}

async fn find_poll_by_param(raw: &str) -> laravel::Result<Option<Poll>> {
    if let Some(p) = Poll::query().filter(Poll::cached_slug.eq(raw)).first().await? {
        return Ok(Some(p));
    }
    if let Some(id) = resolve_friendly_id("Poll", raw).await? {
        return Poll::find(id).await;
    }
    Ok(None)
}

async fn find_tracker_by_param(raw: &str) -> laravel::Result<Option<Tracker>> {
    if let Some(t) = Tracker::query().filter(Tracker::cached_slug.eq(raw)).first().await? {
        return Ok(Some(t));
    }
    if let Some(id) = resolve_friendly_id("Tracker", raw).await? {
        return Tracker::find(id).await;
    }
    Ok(None)
}

async fn find_wiki_page_by_param(raw: &str) -> laravel::Result<Option<WikiPage>> {
    if let Some(w) = WikiPage::query().filter(WikiPage::cached_slug.eq(raw)).first().await? {
        return Ok(Some(w));
    }
    if let Some(id) = resolve_friendly_id("WikiPage", raw).await? {
        return WikiPage::find(id).await;
    }
    Ok(None)
}

fn forum_to_json(f: &Forum) -> Value {
    json!({
        "id": f.id,
        "state": f.state,
        "active": matches!(f.state, ForumState::Active),
        "title": f.title,
        "slug": f.cached_slug,
        "cached_slug": f.cached_slug,
        "first_level": f.first_level(),
        "second_level": f.second_level().unwrap_or(&f.title),
        "position": f.position,
    })
}

async fn load_forums_sidebar_data() -> laravel::Result<(Vec<Value>, Vec<(String, Vec<Value>)>)> {
    let forums = Forum::query().order_by(Forum::position.asc()).get().await?;
    let mut flat = Vec::with_capacity(forums.len());
    let mut grouped: Vec<(String, Vec<Value>)> = Vec::new();
    for f in &forums {
        let fval = forum_to_json(f);
        let group_name = f.first_level().to_string();
        if let Some(entry) = grouped.iter_mut().find(|(k, _)| k == &group_name) {
            entry.1.push(fval.clone());
        } else {
            grouped.push((group_name, vec![fval.clone()]));
        }
        flat.push(fval);
    }
    Ok((flat, grouped))
}

async fn load_active_forums_select_list() -> laravel::Result<Vec<(String, i32)>> {
    let forums = Forum::active_sorted().await?;
    Ok(forums.into_iter().map(|f| (f.title, f.id)).collect())
}

async fn load_tracker_admins() -> Vec<Value> {
    let accounts: Vec<Account> = db::query!(
        "SELECT * FROM accounts WHERE role IN ('admin', 'moderator', 'editor', 'maintainer') ORDER BY login ASC"
    )
    .select_as::<Account>()
    .await
    .unwrap_or_default();
    let mut out = Vec::with_capacity(accounts.len());
    for acc in accounts {
        let Some(uid) = acc.user_id else { continue };
        let name = User::find(uid)
            .await
            .ok()
            .flatten()
            .map(|u| u.display_name().to_string())
            .unwrap_or_else(|| acc.login.clone());
        out.push(json!({
            "account_id": acc.id,
            "user_id": uid,
            "login": acc.login,
            "name": name,
        }));
    }
    out
}

async fn serialize_wiki_version(v: &WikiVersion, public_url: &str) -> Value {
    let user = if let Some(uid) = v.user_id {
        User::find(uid).await.ok().flatten()
    } else {
        None
    };
    let author_name = user
        .as_ref()
        .map(|u| u.display_name().to_string())
        .unwrap_or_default();
    json!({
        "id": v.id,
        "wiki_page_id": v.wiki_page_id,
        "user_id": v.user_id,
        "user": user.as_ref().map(|u| user_to_json(u, public_url)),
        "author_name": author_name,
        "version": v.version,
        "message": v.display_message(),
        "body": v.body,
        "created_at": v.created_at.map(|t| t.to_string()),
    })
}

async fn insert_node_for_content(
    content_type: &str,
    content_id: i32,
    user_id: i32,
    public: bool,
    interest: i32,
) -> laravel::Result<i32> {
    let now = Timestamp::now();
    let pub_val: i32 = if public { 1 } else { 0 };
    let nid = db::query!(
        "INSERT INTO nodes (content_type, content_id, user_id, public, score, interest, cc_licensed, comments_count, created_at, updated_at) \
         VALUES ({content_type}, {content_id}, {user_id}, {pub_val}, 0, {interest}, 0, 0, {now}, {now})"
    )
    .insert_returning_id()
    .await?
    .unwrap_or(0) as i32;
    Ok(nid)
}

async fn record_friendly_slug(sluggable_type: &str, sluggable_id: i32, slug: &str) {
    let now = Timestamp::now();
    let _: Result<_, _> = db::query!(
        "INSERT INTO friendly_id_slugs (slug, sluggable_id, sluggable_type, created_at) \
         VALUES ({slug}, {sluggable_id}, {sluggable_type}, {now})"
    )
    .insert()
    .await;
}

// =============================================================================
// 1. ForumsController
// =============================================================================

pub async fn forums_index(request: Request) -> laravel::Result<Response> {
    forums_index_impl(request, false).await
}

pub async fn forums_index_atom(request: Request) -> laravel::Result<Response> {
    forums_index_impl(request, true).await
}

async fn forums_index_impl(request: Request, force_atom: bool) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    let atom = force_atom || request_wants_atom(&request, None);
    let order = valid_order(query_param(&request, "order").as_deref());
    let page = page_param(&request);
    let offset = ((page - 1).max(0) * PER_PAGE) as u64;

    let (forums, forums_grouped) = load_forums_sidebar_data().await?;
    let (raw_nodes, total) = query_public_nodes(&["Post"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build("/forums", page, total, PER_PAGE);

    ctx.titles = vec!["Les forums".to_string(), "LinuxFr.org".to_string()];
    ctx.description = "Liste des messages dans les forums de LinuxFr.org".to_string();

    let template = if atom { "forums.index_atom" } else { "forums.index" };
    let data = json!({
        "controller_name": "forums",
        "action_name": "index",
        "current_path": request.path(),
        "root_url": format!("{}/forums", ctx.public_url),
        "forums": forums,
        "forums_grouped": forums_grouped,
        "order": order,
        "valid_orders": VALID_ORDERS,
        "nodes": nodes,
        "pagination": pagination,
    });
    if atom {
        render_format(template, "application/atom+xml; charset=utf-8", &ctx, data)
    } else {
        render_view(template, &ctx, data)
    }
}

pub async fn forums_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let (slug, ext) = strip_format(&raw_id, &["atom"]);
    let atom = request_wants_atom(&request, ext);
    let Some(forum) = find_forum_by_param(slug).await? else {
        return Ok(error_404());
    };

    let mut ctx = build_layout_context(&request).await?;
    let order = valid_order(query_param(&request, "order").as_deref());
    let page = page_param(&request);
    let limit = PER_PAGE as u64;
    let offset = ((page - 1).max(0) * PER_PAGE) as u64;

    let fid = forum.id;
    let total: i64 = db::query!(
        "SELECT COUNT(*) FROM posts p INNER JOIN nodes n ON n.content_type = 'Post' AND n.content_id = p.id \
         WHERE p.forum_id = {fid} AND n.public = 1"
    )
    .scalar()
    .await?
    .unwrap_or(0);

    let nodes: Vec<Node> = match order {
        "score" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN posts p ON n.content_type = 'Post' AND n.content_id = p.id \
             WHERE p.forum_id = {fid} AND n.public = 1 ORDER BY n.score DESC LIMIT {limit} OFFSET {offset}"
        )
        .select_as::<Node>()
        .await?,
        "comments_count" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN posts p ON n.content_type = 'Post' AND n.content_id = p.id \
             WHERE p.forum_id = {fid} AND n.public = 1 ORDER BY n.comments_count DESC LIMIT {limit} OFFSET {offset}"
        )
        .select_as::<Node>()
        .await?,
        "last_commented_at" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN posts p ON n.content_type = 'Post' AND n.content_id = p.id \
             WHERE p.forum_id = {fid} AND n.public = 1 ORDER BY n.last_commented_at DESC LIMIT {limit} OFFSET {offset}"
        )
        .select_as::<Node>()
        .await?,
        "interest" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN posts p ON n.content_type = 'Post' AND n.content_id = p.id \
             WHERE p.forum_id = {fid} AND n.public = 1 ORDER BY n.interest DESC LIMIT {limit} OFFSET {offset}"
        )
        .select_as::<Node>()
        .await?,
        _ => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN posts p ON n.content_type = 'Post' AND n.content_id = p.id \
             WHERE p.forum_id = {fid} AND n.public = 1 ORDER BY n.created_at DESC LIMIT {limit} OFFSET {offset}"
        )
        .select_as::<Node>()
        .await?,
    };

    let posts = hydrate_nodes_for_view(&nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let (forums, forums_grouped) = load_forums_sidebar_data().await?;
    let base_path = format!("/forums/{}", forum.cached_slug);
    let pagination = PaginationData::build(&base_path, page, total, PER_PAGE);

    if !atom && !matches!(forum.state, ForumState::Active) && !ctx.flash.contains_key("alert") {
        ctx.flash.insert(
            "alert".to_string(),
            "Attention, ce forum a été archivé et n’accueille plus de nouvelles discussions.".to_string(),
        );
    }

    ctx.titles = vec![format!("Forum {}", forum.title), "LinuxFr.org".to_string()];
    ctx.description = format!("Forum {} sur LinuxFr.org", forum.title);

    let template = if atom { "forums.show_atom" } else { "forums.show" };
    let data = json!({
        "controller_name": "forums",
        "action_name": "show",
        "current_path": request.path(),
        "root_url": format!("{}/forums/{}", ctx.public_url, forum.cached_slug),
        "forum": forum_to_json(&forum),
        "forums": forums,
        "forums_grouped": forums_grouped,
        "order": order,
        "valid_orders": VALID_ORDERS,
        "posts": posts,
        "pagination": pagination,
    });
    if atom {
        render_format(template, "application/atom+xml; charset=utf-8", &ctx, data)
    } else {
        render_view(template, &ctx, data)
    }
}

// =============================================================================
// 2. PostsController
// =============================================================================

#[derive(Default, Deserialize)]
struct PostFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    forum_id: String,
    #[serde(default)]
    wiki_body: String,
    #[serde(default)]
    cc_licensed: String,
}

#[derive(Default, Deserialize)]
struct PostSubmitForm {
    #[serde(default)]
    post: PostFieldsInput,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    commit: String,
}

pub async fn posts_index(Params(forum_id): Params<String>) -> laravel::Result<Redirect> {
    let Some(forum) = find_forum_by_param(&forum_id).await? else {
        return Ok(Redirect::to("/forums"));
    };
    Ok(Redirect::to(format!("/forums/{}", forum.cached_slug)).permanent())
}

pub async fn posts_new(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !auth.account.is_active_for_authentication() {
        return Ok(error_403());
    }
    let forum_id_q = query_param(&request, "forum_id").and_then(|s| s.parse::<i32>().ok());
    let forums_select_list = load_active_forums_select_list().await?;

    ctx.titles = vec!["Poster dans un forum".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "posts.new",
        &ctx,
        json!({
            "controller_name": "posts",
            "action_name": "new",
            "current_path": request.path(),
            "post": {
                "new_record": true,
                "forum_id": forum_id_q,
                "title": "",
                "wiki_body": "",
                "cc_licensed": false,
            },
            "forums_select_list": forums_select_list,
            "tags_param": "",
            "preview_mode": false,
        }),
    )
}

pub async fn posts_create(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    if !auth.account.is_active_for_authentication() {
        return Ok(error_403());
    }

    let form: PostSubmitForm = parse_form_input(&request);
    let title = form.post.title.trim().to_string();
    let wiki_body = form.post.wiki_body.clone();
    let forum_id = form.post.forum_id.trim().parse::<i32>().ok();
    let cc_licensed = matches!(form.post.cc_licensed.as_str(), "1" | "true" | "on");
    let preview_mode = form.commit == "Prévisualiser";

    let mut errors: Vec<String> = Vec::new();
    let forum = match forum_id {
        Some(fid) => Forum::find(fid).await?,
        None => None,
    };
    if forum.as_ref().is_none_or(|f| !matches!(f.state, ForumState::Active)) {
        errors.push("Le forum sélectionné est invalide ou archivé".to_string());
    }
    if title.is_empty() || title.chars().count() > Post::MAX_TITLE_LEN {
        errors.push("Le sujet du message doit être renseigné (160 caractères max)".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("Le corps du message ne peut pas être vide".to_string());
    }

    let mut ctx = build_layout_context(&request).await?;
    let pctx = PipelineContext::default();
    let rendered_body = pipeline::render_async(&wiki_body, &pctx).await;

    if !preview_mode && errors.is_empty() {
        let forum = forum.unwrap();
        let slug = unique_slug("posts", &slugify(&title)).await;
        let trunc = lf_truncate(&rendered_body, 0);
        let now = Timestamp::now();
        let user_id = auth.account.user_id.unwrap_or(User::ANONYMOUS_USER_ID);

        let fid = forum.id;
        let pid = db::query!(
            "INSERT INTO posts (forum_id, title, cached_slug, body, wiki_body, truncated_body, created_at, updated_at) \
             VALUES ({fid}, {title}, {slug}, {rendered_body}, {wiki_body}, {trunc}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        record_friendly_slug("Post", pid, &slug).await;
        let nid = insert_node_for_content("Post", pid, user_id, true, Forum::INTEREST_COEFFICIENT as i32).await?;
        let cc = i32::from(cc_licensed);
        let _ = db::query!("UPDATE nodes SET cc_licensed = {cc} WHERE id = {nid}")
            .update()
            .await;
        apply_tags_to_node(nid, &form.tags, &auth).await;

        if let Ok(session) = request.session() {
            session.flash("notice", "Votre message a bien été créé");
        }
        return Ok(Redirect::to(format!("/forums/{}/posts/{slug}", forum.cached_slug)).into_response());
    }

    let forums_select_list = load_active_forums_select_list().await?;
    let user_val = auth.user.as_ref().map(|u| user_to_json(u, &ctx.public_url));
    ctx.titles = vec!["Poster dans un forum".to_string(), "LinuxFr.org".to_string()];

    render_view(
        "posts.new",
        &ctx,
        json!({
            "controller_name": "posts",
            "action_name": "new",
            "current_path": request.path(),
            "post": {
                "new_record": true,
                "forum_id": forum_id,
                "forum": forum.as_ref().map(forum_to_json),
                "title": title,
                "wiki_body": wiki_body,
                "body": rendered_body,
                "cc_licensed": cc_licensed,
                "user": user_val,
                "errors": errors,
                "valid": errors.is_empty(),
            },
            "forums_select_list": forums_select_list,
            "tags_param": form.tags,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn posts_show(
    Params((raw_forum, raw_id)): Params<(String, String)>,
    request: Request,
) -> laravel::Result<Response> {
    let (post_slug, ext) = strip_format(&raw_id, &["md"]);
    let md = request_wants_md(&request, ext);

    let Some(forum) = find_forum_by_param(&raw_forum).await? else {
        if let Some(p) = find_post_by_param(None, post_slug).await? {
            if let Some(f) = Forum::find(p.forum_id).await? {
                return Ok(Redirect::to(format!("/forums/{}/posts/{}", f.cached_slug, p.cached_slug)).into_response());
            }
        }
        return Ok(error_404());
    };

    let post = match find_post_by_param(Some(forum.id), post_slug).await? {
        Some(p) => p,
        None => {
            if let Some(p) = find_post_by_param(None, post_slug).await? {
                if let Some(f) = Forum::find(p.forum_id).await? {
                    return Ok(Redirect::to(format!("/forums/{}/posts/{}", f.cached_slug, p.cached_slug)).into_response());
                }
            }
            return Ok(error_404());
        }
    };

    let Some(node) = find_node_for_content("Post", post.id).await? else {
        return Ok(error_404());
    };

    let mut ctx = build_layout_context(&request).await?;
    let is_public = node.public;
    let is_amr = ctx.current_account.as_ref().is_some_and(|a| a.account.is_amr());
    if !is_public && !is_amr {
        return Ok(error_403());
    }

    let canonical_path = if md {
        format!("/forums/{}/posts/{}.md", forum.cached_slug, post.cached_slug)
    } else {
        format!("/forums/{}/posts/{}", forum.cached_slug, post.cached_slug)
    };
    if request.path() != canonical_path {
        return Ok(Redirect::to(canonical_path).permanent().into_response());
    }

    if !md {
        if let Some(ref acc) = ctx.current_account {
            mark_node_read(node.id, acc.account.id).await;
        }
        if !is_public && !ctx.flash.contains_key("alert") {
            ctx.flash.insert(
                "alert".to_string(),
                "Attention, ce message a été supprimé et n’est visible que par l’équipe d'administration"
                    .to_string(),
            );
        }
    }

    let Some(mut item) = build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, true).await else {
        return Ok(error_404());
    };
    let node_content_val = item.get("node").and_then(|n| n.get("content")).cloned().unwrap_or_default();
    let threads = load_comment_threads_json(node.id, &node_content_val, ctx.current_account.as_ref(), &ctx.public_url).await?;
    if let Some(obj) = item.as_object_mut() {
        obj.insert("wiki_body".into(), json!(post.wiki_body));
        obj.insert(
            "can_destroy".into(),
            json!(ctx.current_account.as_ref().is_some_and(|a| post.destroyable_by(&a.account))),
        );
        if let Some(node_obj) = obj.get_mut("node").and_then(Value::as_object_mut) {
            node_obj.insert("threads".into(), json!(threads));
        }
    }

    let mut resp = if md {
        render_format(
            "posts.show_md",
            "text/markdown; charset=utf-8",
            &ctx,
            json!({
                "controller_name": "posts",
                "action_name": "show",
                "current_path": request.path(),
                "forum": forum_to_json(&forum),
                "post": item,
            }),
        )?
    } else {
        ctx.titles = vec![
            format!("{} (Forum {})", post.title, forum.title),
            "LinuxFr.org".to_string(),
        ];
        ctx.description = post.title.clone();
        render_view(
            "posts.show",
            &ctx,
            json!({
                "controller_name": "posts",
                "action_name": "show",
                "current_path": request.path(),
                "forum": forum_to_json(&forum),
                "post": item,
            }),
        )?
    };
    resp.headers_mut().insert(
        header::LINK,
        format!("<{}/forums/{}/posts/{}>; rel=\"canonical\"", ctx.public_url, forum.cached_slug, post.cached_slug)
            .parse()
            .unwrap_or_else(|_| header::HeaderValue::from_static("")),
    );
    Ok(resp)
}

pub async fn posts_edit(
    Params((raw_forum, raw_id)): Params<(String, String)>,
    request: Request,
) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(forum) = find_forum_by_param(&raw_forum).await? else {
        return Ok(error_404());
    };
    let Some(post) = find_post_by_param(Some(forum.id), &raw_id).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("Post", post.id).await? else {
        return Ok(error_404());
    };
    if !post.updatable_by(&auth.account, node.user_id) {
        return Ok(error_403());
    }

    let mut ctx = build_layout_context(&request).await?;
    let forums_select_list = load_active_forums_select_list().await?;
    ctx.titles = vec![format!("Modifier « {} »", post.title), "LinuxFr.org".to_string()];

    render_view(
        "posts.edit",
        &ctx,
        json!({
            "controller_name": "posts",
            "action_name": "edit",
            "current_path": request.path(),
            "forum": forum_to_json(&forum),
            "post": {
                "id": post.id,
                "new_record": false,
                "persisted": true,
                "slug": post.cached_slug,
                "cached_slug": post.cached_slug,
                "forum_id": post.forum_id,
                "forum": forum_to_json(&forum),
                "title": post.title,
                "wiki_body": post.wiki_body,
                "body": post.body,
                "can_destroy": post.destroyable_by(&auth.account),
            },
            "forums_select_list": forums_select_list,
            "preview_mode": true,
        }),
    )
}

pub async fn posts_update(
    Params((raw_forum, raw_id)): Params<(String, String)>,
    request: Request,
) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(forum) = find_forum_by_param(&raw_forum).await? else {
        return Ok(error_404());
    };
    let Some(post) = find_post_by_param(Some(forum.id), &raw_id).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("Post", post.id).await? else {
        return Ok(error_404());
    };
    if !post.updatable_by(&auth.account, node.user_id) {
        return Ok(error_403());
    }

    let form: PostSubmitForm = parse_form_input(&request);
    let title = form.post.title.trim().to_string();
    let wiki_body = form.post.wiki_body.clone();
    let new_forum_id = form.post.forum_id.trim().parse::<i32>().unwrap_or(post.forum_id);
    let preview_mode = form.commit == "Prévisualiser";

    let new_forum = Forum::find(new_forum_id).await?;
    let mut errors: Vec<String> = Vec::new();
    if new_forum.is_none() {
        errors.push("Le forum sélectionné est invalide".to_string());
    }
    if title.is_empty() || title.chars().count() > Post::MAX_TITLE_LEN {
        errors.push("Le sujet du message est invalide".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("Le corps du message ne peut pas être vide".to_string());
    }

    let mut ctx = build_layout_context(&request).await?;
    let pctx = PipelineContext::default();
    let rendered_body = pipeline::render_async(&wiki_body, &pctx).await;

    if !preview_mode && errors.is_empty() {
        let trunc = lf_truncate(&rendered_body, 0);
        let now = Timestamp::now();
        let target_forum = new_forum.unwrap();
        let fid = target_forum.id;
        let pid = post.id;
        let _ = db::query!(
            "UPDATE posts SET forum_id = {fid}, title = {title}, body = {rendered_body}, wiki_body = {wiki_body}, truncated_body = {trunc}, updated_at = {now} WHERE id = {pid}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash("notice", "Votre message a bien été modifié");
        }
        return Ok(Redirect::to(format!("/forums/{}/posts/{}", target_forum.cached_slug, post.cached_slug)).into_response());
    }

    if !preview_mode && !errors.is_empty() {
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer ce message".to_string());
    }
    let forums_select_list = load_active_forums_select_list().await?;
    let display_forum = new_forum.as_ref().unwrap_or(&forum);
    ctx.titles = vec![format!("Modifier « {} »", title), "LinuxFr.org".to_string()];

    render_view(
        "posts.edit",
        &ctx,
        json!({
            "controller_name": "posts",
            "action_name": "edit",
            "current_path": request.path(),
            "forum": forum_to_json(display_forum),
            "post": {
                "id": post.id,
                "new_record": false,
                "persisted": true,
                "slug": post.cached_slug,
                "cached_slug": post.cached_slug,
                "forum_id": display_forum.id,
                "forum": forum_to_json(display_forum),
                "title": title,
                "wiki_body": wiki_body,
                "body": rendered_body,
                "can_destroy": post.destroyable_by(&auth.account),
                "errors": errors,
                "valid": errors.is_empty(),
            },
            "forums_select_list": forums_select_list,
            "preview_mode": true,
        }),
    )
}

pub async fn posts_destroy(
    Params((raw_forum, raw_id)): Params<(String, String)>,
    request: Request,
) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(forum) = find_forum_by_param(&raw_forum).await? else {
        return Ok(error_404());
    };
    let Some(post) = find_post_by_param(Some(forum.id), &raw_id).await? else {
        return Ok(error_404());
    };
    if !post.destroyable_by(&auth.account) {
        return Ok(error_403());
    }
    if let Some(node) = find_node_for_content("Post", post.id).await? {
        let now = Timestamp::now();
        let nid = node.id;
        let _ = db::query!("UPDATE nodes SET public = 0, updated_at = {now} WHERE id = {nid}")
            .update()
            .await?;
    }
    let ctx = build_layout_context(&request).await?;
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    push_amr_board_notification(&format!(
        "Le message {}/forums/{}/posts/{} a été supprimé par {actor_name} {}/users/{actor_slug}",
        ctx.public_url, forum.cached_slug, post.cached_slug, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "Votre message a bien été supprimé");
    }
    Ok(Redirect::to(format!("/forums/{}", forum.cached_slug)).into_response())
}

// =============================================================================
// 3. PollsController
// =============================================================================

#[derive(Default, Deserialize)]
struct PollAnswerInput {
    #[serde(default)]
    answer: String,
}

#[derive(Default, Deserialize)]
struct PollFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    wiki_explanations: String,
    #[serde(default)]
    answers_attributes: BTreeMap<String, PollAnswerInput>,
}

#[derive(Default, Deserialize)]
struct PollSubmitForm {
    #[serde(default)]
    poll: PollFieldsInput,
    #[serde(default)]
    commit: String,
}

pub async fn polls_index(request: Request) -> laravel::Result<Response> {
    polls_index_impl(request, false).await
}

pub async fn polls_index_atom(request: Request) -> laravel::Result<Response> {
    polls_index_impl(request, true).await
}

async fn polls_index_impl(request: Request, force_atom: bool) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    let atom = force_atom || request_wants_atom(&request, None);
    let order = valid_order(query_param(&request, "order").as_deref());
    let page = page_param(&request);
    let first_page = page <= 1;
    let limit = PER_PAGE as u64;
    let offset = ((page - 1).max(0) * PER_PAGE) as u64;

    let total: i64 = if first_page {
        db::query!(
            "SELECT COUNT(*) FROM polls p INNER JOIN nodes n ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state IN ('published', 'archived') AND n.public = 1"
        )
        .scalar()
        .await?
        .unwrap_or(0)
    } else {
        db::query!(
            "SELECT COUNT(*) FROM polls p INNER JOIN nodes n ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state = 'archived' AND n.public = 1"
        )
        .scalar()
        .await?
        .unwrap_or(0)
    };

    let nodes: Vec<Node> = match (first_page, order) {
        (true, "score") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state IN ('published', 'archived') AND n.public = 1 ORDER BY n.score DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (true, "comments_count") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state IN ('published', 'archived') AND n.public = 1 ORDER BY n.comments_count DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (true, "last_commented_at") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state IN ('published', 'archived') AND n.public = 1 ORDER BY n.last_commented_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (true, "interest") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state IN ('published', 'archived') AND n.public = 1 ORDER BY n.interest DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (true, _) => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state IN ('published', 'archived') AND n.public = 1 ORDER BY n.created_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (false, "score") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state = 'archived' AND n.public = 1 ORDER BY n.score DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (false, "comments_count") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state = 'archived' AND n.public = 1 ORDER BY n.comments_count DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (false, "last_commented_at") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state = 'archived' AND n.public = 1 ORDER BY n.last_commented_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (false, "interest") => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state = 'archived' AND n.public = 1 ORDER BY n.interest DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
        (false, _) => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN polls p ON n.content_type = 'Poll' AND n.content_id = p.id \
             WHERE p.state = 'archived' AND n.public = 1 ORDER BY n.created_at DESC LIMIT {limit} OFFSET {offset}"
        ).select_as::<Node>().await?,
    };

    let polls = hydrate_nodes_for_view(&nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build("/sondages", page, total, PER_PAGE);
    ctx.titles = vec!["Les sondages".to_string(), "LinuxFr.org".to_string()];
    ctx.description = "Liste des sondages sur LinuxFr.org".to_string();

    let template = if atom { "polls.index_atom" } else { "polls.index" };
    let data = json!({
        "controller_name": "polls",
        "action_name": "index",
        "current_path": request.path(),
        "root_url": format!("{}/sondages", ctx.public_url),
        "order": order,
        "valid_orders": VALID_ORDERS,
        "polls": polls,
        "pagination": pagination,
    });
    if atom {
        render_format(template, "application/atom+xml; charset=utf-8", &ctx, data)
    } else {
        render_view(template, &ctx, data)
    }
}

pub async fn polls_new(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    if !auth.account.is_active_for_authentication() {
        return Ok(error_403());
    }
    let mut ctx = build_layout_context(&request).await?;
    ctx.titles = vec!["Proposer un sondage".to_string(), "LinuxFr.org".to_string()];
    let empty_answers: Vec<Value> = (0..6).map(|i| json!({ "answer": "", "position": i })).collect();

    render_view(
        "polls.new",
        &ctx,
        json!({
            "controller_name": "polls",
            "action_name": "new",
            "current_path": request.path(),
            "poll": {
                "new_record": true,
                "title": "",
                "wiki_explanations": "",
                "answers": empty_answers,
            },
            "preview_mode": false,
        }),
    )
}

pub async fn polls_create(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    if !auth.account.is_active_for_authentication() {
        return Ok(error_403());
    }

    let form: PollSubmitForm = parse_form_input(&request);
    let title = form.poll.title.trim().to_string();
    let wiki_explanations = form.poll.wiki_explanations.clone();
    let preview_mode = form.commit == "Prévisualiser";

    let mut clean_answers: Vec<String> = form
        .poll
        .answers_attributes
        .values()
        .map(|a| a.answer.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect();
    if clean_answers.len() > 12 {
        clean_answers.truncate(12);
    }

    let mut errors: Vec<String> = Vec::new();
    if title.is_empty() || title.chars().count() > Poll::MAX_TITLE_LEN {
        errors.push("La question du sondage doit être renseignée (128 caractères max)".to_string());
    }
    if clean_answers.len() < 2 {
        errors.push("Un sondage doit comporter au moins deux réponses possibles".to_string());
    }

    let mut ctx = build_layout_context(&request).await?;
    let pctx = PipelineContext::default();
    let explanations = pipeline::render_async(&wiki_explanations, &pctx).await;

    if !preview_mode && errors.is_empty() {
        let slug = unique_slug("polls", &slugify(&title)).await;
        let now = Timestamp::now();
        let pid = db::query!(
            "INSERT INTO polls (state, title, cached_slug, explanations, wiki_explanations, created_at, updated_at) \
             VALUES ('proposed', {title}, {slug}, {explanations}, {wiki_explanations}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        record_friendly_slug("Poll", pid, &slug).await;
        for (idx, ans) in clean_answers.iter().enumerate() {
            let pos = idx as i32;
            let _ = db::query!(
                "INSERT INTO poll_answers (poll_id, answer, votes, position, created_at, updated_at) \
                 VALUES ({pid}, {ans}, 0, {pos}, {now}, {now})"
            )
            .insert()
            .await?;
        }
        let user_id = auth.account.user_id.unwrap_or(User::ANONYMOUS_USER_ID);
        let _ = insert_node_for_content("Poll", pid, user_id, false, Poll::INTEREST_COEFFICIENT as i32).await?;

        if let Ok(session) = request.session() {
            session.flash(
                "notice",
                "L’équipe de modération de LinuxFr.org vous remercie pour votre proposition de sondage",
            );
        }
        return Ok(Redirect::to("/sondages").into_response());
    }

    let mut padded_answers: Vec<Value> = clean_answers
        .iter()
        .enumerate()
        .map(|(i, a)| json!({
            "answer": a,
            "formatted": format_poll_answer(a),
            "votes": 0,
            "position": i,
            "percent": "0%",
        }))
        .collect();
    while padded_answers.len() < 6 {
        let i = padded_answers.len();
        padded_answers.push(json!({ "answer": "", "position": i }));
    }

    ctx.titles = vec!["Proposer un sondage".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "polls.new",
        &ctx,
        json!({
            "controller_name": "polls",
            "action_name": "new",
            "current_path": request.path(),
            "poll": {
                "new_record": true,
                "title": title,
                "wiki_explanations": wiki_explanations,
                "explanations": explanations,
                "answers": padded_answers,
                "total_votes": 0,
                "published": false,
                "answerable": false,
                "errors": errors,
                "valid": errors.is_empty(),
            },
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn polls_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let (slug, ext) = strip_format(&raw_id, &["md"]);
    let md = request_wants_md(&request, ext);
    let Some(poll) = find_poll_by_param(slug).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("Poll", poll.id).await? else {
        return Ok(error_404());
    };

    let mut ctx = build_layout_context(&request).await?;
    let is_amr = ctx.current_account.as_ref().is_some_and(|a| a.account.is_amr());
    if !poll.viewable_by(ctx.current_account.as_ref().map(|a| &a.account)) {
        return Ok(error_403());
    }
    if !matches!(poll.state, PollState::Published | PollState::Archived) {
        if is_amr {
            return Ok(Redirect::to(format!("/moderation/sondages/{}", poll.cached_slug)).into_response());
        }
        return Ok(error_403());
    }

    let canonical_path = if md {
        format!("/sondages/{}.md", poll.cached_slug)
    } else {
        format!("/sondages/{}", poll.cached_slug)
    };
    if request.path() != canonical_path {
        return Ok(Redirect::to(canonical_path).permanent().into_response());
    }

    if !md {
        if let Some(ref acc) = ctx.current_account {
            mark_node_read(node.id, acc.account.id).await;
        }
        if !node.public && !ctx.flash.contains_key("alert") {
            ctx.flash.insert(
                "alert".to_string(),
                "Attention, ce sondage a été supprimé et n’est visible que par l’équipe d'administration"
                    .to_string(),
            );
        }
    }

    let Some(mut item) = build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, true).await else {
        return Ok(error_404());
    };
    let show_results = query_param(&request, "results").is_some();
    let ip = request.ip().to_string();
    let has_voted = redis::exists(poll.voter_ip_redis_key(&ip)).await.unwrap_or(false);
    let effective_published = matches!(poll.state, PollState::Published) && !show_results;

    let node_content_val = item.get("node").and_then(|n| n.get("content")).cloned().unwrap_or_default();
    let threads = load_comment_threads_json(node.id, &node_content_val, ctx.current_account.as_ref(), &ctx.public_url).await?;
    if let Some(obj) = item.as_object_mut() {
        obj.insert("wiki_explanations".into(), json!(poll.wiki_explanations));
        obj.insert("published".into(), json!(effective_published));
        obj.insert("answerable".into(), json!(effective_published && !has_voted));
        if let Some(node_obj) = obj.get_mut("node").and_then(Value::as_object_mut) {
            node_obj.insert("threads".into(), json!(threads));
        }
    }

    let mut resp = if md {
        render_format(
            "polls.show_md",
            "text/markdown; charset=utf-8",
            &ctx,
            json!({
                "controller_name": "polls",
                "action_name": "show",
                "current_path": request.path(),
                "poll": item,
            }),
        )?
    } else {
        ctx.titles = vec![poll.title.clone(), "Sondages".to_string(), "LinuxFr.org".to_string()];
        ctx.description = poll.title.clone();
        render_view(
            "polls.show",
            &ctx,
            json!({
                "controller_name": "polls",
                "action_name": "show",
                "current_path": request.path(),
                "poll": item,
            }),
        )?
    };
    resp.headers_mut().insert(
        header::LINK,
        format!("<{}/sondages/{}>; rel=\"canonical\"", ctx.public_url, poll.cached_slug)
            .parse()
            .unwrap_or_else(|_| header::HeaderValue::from_static("")),
    );
    Ok(resp)
}

#[derive(Default, Deserialize)]
struct PollVoteForm {
    #[serde(default)]
    position: String,
}

pub async fn polls_vote(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let Some(poll) = find_poll_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let ip = request.ip().to_string();
    let redis_key = poll.voter_ip_redis_key(&ip);
    let already_voted = redis::exists(&redis_key).await.unwrap_or(false);
    if !matches!(poll.state, PollState::Published) || already_voted {
        return Ok(error_403());
    }

    let form: PollVoteForm = parse_form_input(&request);
    let pos = form.position.trim().parse::<i32>().ok();
    let answer = if let Some(p) = pos {
        PollAnswer::query()
            .filter(PollAnswer::poll_id.eq(poll.id) & PollAnswer::position.eq(p))
            .first()
            .await?
    } else {
        None
    };

    let target = format!("/sondages/{}", poll.cached_slug);
    if let Some(ans) = answer {
        let now = Timestamp::now();
        let aid = ans.id;
        let _ = db::query!(
            "UPDATE poll_answers SET votes = votes + 1, updated_at = {now} WHERE id = {aid}"
        )
        .update()
        .await?;
        if let Ok(mut conn) = redis::default_connection() {
            let _: Result<(), _> = conn.set_ex(&redis_key, "1", Poll::VOTE_TTL_SECONDS).await;
        }
        if let Ok(session) = request.session() {
            session.flash("notice", "Merci d’avoir voté pour ce sondage");
        }
    } else if let Ok(session) = request.session() {
        session.flash("alert", "Veuillez choisir une proposition avant de voter");
    }
    Ok(Redirect::to(target).into_response())
}

// =============================================================================
// 4. TrackersController
// =============================================================================

#[derive(Default, Deserialize)]
struct TrackerFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    category_id: String,
    #[serde(default)]
    wiki_body: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    assigned_to_user_id: String,
    #[serde(default)]
    pot_de_miel: String,
}

#[derive(Default, Deserialize)]
struct TrackerSubmitForm {
    #[serde(default)]
    tracker: TrackerFieldsInput,
    #[serde(default)]
    commit: String,
}

fn parse_tracker_state(s: &str) -> Option<TrackerState> {
    match s.trim().to_ascii_lowercase().as_str() {
        "opened" => Some(TrackerState::Opened),
        "fixed" => Some(TrackerState::Fixed),
        "invalid" => Some(TrackerState::Invalid),
        _ => None,
    }
}

pub async fn trackers_index(request: Request) -> laravel::Result<Response> {
    trackers_index_impl(request, false).await
}

pub async fn trackers_index_atom(request: Request) -> laravel::Result<Response> {
    trackers_index_impl(request, true).await
}

async fn trackers_index_impl(request: Request, force_atom: bool) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    let atom = force_atom || request_wants_atom(&request, None);
    let order = valid_order(query_param(&request, "order").as_deref());
    let page = page_param(&request);

    let state_param = query_param(&request, "tracker[state]").unwrap_or_else(|| {
        if query_param(&request, "commit").is_some() {
            String::new()
        } else {
            "opened".to_string()
        }
    });
    let cat_id_param = query_param(&request, "tracker[category_id]").and_then(|s| s.parse::<i32>().ok());
    let assigned_raw = query_param(&request, "tracker[assigned_to_user_id]");
    let assigned_param = assigned_raw.as_deref().and_then(|s| s.parse::<i32>().ok());

    let parsed_state = if state_param.is_empty() {
        None
    } else {
        parse_tracker_state(&state_param)
    };
    let state_str = parsed_state.map(|s| match s {
        TrackerState::Opened => "opened",
        TrackerState::Fixed => "fixed",
        TrackerState::Invalid => "invalid",
    });

    // Fetch visible trackers joined with nodes, ordered and filtered.
    let order_clause = match order {
        "score" => "n.score DESC",
        "comments_count" => "n.comments_count DESC",
        "last_commented_at" => "n.last_commented_at DESC",
        "interest" => "n.interest DESC",
        _ => "t.created_at DESC",
    };

    let all_rows: Vec<Node> = match order_clause {
        "n.score DESC" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN trackers t ON n.content_type = 'Tracker' AND n.content_id = t.id \
             WHERE n.public = 1 ORDER BY n.score DESC"
        ).select_as::<Node>().await?,
        "n.comments_count DESC" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN trackers t ON n.content_type = 'Tracker' AND n.content_id = t.id \
             WHERE n.public = 1 ORDER BY n.comments_count DESC"
        ).select_as::<Node>().await?,
        "n.last_commented_at DESC" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN trackers t ON n.content_type = 'Tracker' AND n.content_id = t.id \
             WHERE n.public = 1 ORDER BY n.last_commented_at DESC"
        ).select_as::<Node>().await?,
        "n.interest DESC" => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN trackers t ON n.content_type = 'Tracker' AND n.content_id = t.id \
             WHERE n.public = 1 ORDER BY n.interest DESC"
        ).select_as::<Node>().await?,
        _ => db::query!(
            "SELECT n.* FROM nodes n INNER JOIN trackers t ON n.content_type = 'Tracker' AND n.content_id = t.id \
             WHERE n.public = 1 ORDER BY t.created_at DESC"
        ).select_as::<Node>().await?,
    };

    let all_trackers = Tracker::query().get().await?;
    let tracker_by_id: std::collections::HashMap<i32, Tracker> =
        all_trackers.into_iter().map(|t| (t.id, t)).collect();

    let total_count: i64 = all_rows.len() as i64;
    let opened_count: i64 = all_rows
        .iter()
        .filter(|n| {
            n.content_id
                .and_then(|cid| tracker_by_id.get(&cid))
                .is_some_and(|t| matches!(t.state, TrackerState::Opened))
        })
        .count() as i64;

    let filtered_nodes: Vec<Node> = all_rows
        .into_iter()
        .filter(|n| {
            let Some(cid) = n.content_id else { return false };
            let Some(t) = tracker_by_id.get(&cid) else { return false };
            if let Some(st) = parsed_state {
                if t.state != st {
                    return false;
                }
            }
            if let Some(cat_id) = cat_id_param {
                if t.category_id != cat_id {
                    return false;
                }
            }
            if let Some(aid) = assigned_param {
                if aid == 0 {
                    if t.assigned_to_user_id.is_some() {
                        return false;
                    }
                } else if t.assigned_to_user_id != Some(aid) {
                    return false;
                }
            }
            true
        })
        .collect();

    let filtered_total = filtered_nodes.len() as i64;
    let paged_nodes: Vec<Node> = if atom {
        filtered_nodes.into_iter().take(PER_PAGE as usize).collect()
    } else {
        let start = ((page - 1).max(0) * TRACKER_PER_PAGE) as usize;
        filtered_nodes
            .into_iter()
            .skip(start)
            .take(TRACKER_PER_PAGE as usize)
            .collect()
    };

    let trackers = hydrate_nodes_for_view(&paged_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let categories = Category::ordered().await.unwrap_or_default();
    let tracker_admins = load_tracker_admins().await;
    let pagination = PaginationData::build("/suivi", page, filtered_total, TRACKER_PER_PAGE);

    ctx.titles = vec![
        "Le suivi des suggestions et bogues concernant le site".to_string(),
        "LinuxFr.org".to_string(),
    ];
    ctx.description = "Suivi des bogues et suggestions de LinuxFr.org".to_string();

    let template = if atom { "trackers.index_atom" } else { "trackers.index" };
    let data = json!({
        "controller_name": "trackers",
        "action_name": "index",
        "current_path": request.path(),
        "root_url": format!("{}/suivi", ctx.public_url),
        "opened_count": opened_count,
        "total_count": total_count,
        "order": order,
        "tracker": {
            "state": state_str.unwrap_or(""),
            "category_id": cat_id_param,
            "assigned_to_user_id": assigned_param,
        },
        "categories": categories,
        "tracker_admins": tracker_admins,
        "trackers": trackers,
        "pagination": pagination,
    });
    if atom {
        render_format(template, "application/atom+xml; charset=utf-8", &ctx, data)
    } else {
        render_view(template, &ctx, data)
    }
}

pub async fn trackers_comments_atom(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let rows: Vec<Comment> = db::query!(
        "SELECT c.* FROM comments c INNER JOIN nodes n ON c.node_id = n.id \
         WHERE c.state = 'published' AND n.content_type = 'Tracker' \
         ORDER BY c.created_at DESC LIMIT 20"
    )
    .select_as::<Comment>()
    .await?;

    let mut comments_json = Vec::with_capacity(rows.len());
    for c in rows {
        let user = if let Some(uid) = c.user_id {
            User::find(uid).await.ok().flatten()
        } else {
            None
        };
        let node = Node::find(c.node_id).await.ok().flatten();
        let tracker = match node.as_ref().and_then(|n| n.content_id) {
            Some(tid) => Tracker::find(tid).await.ok().flatten(),
            None => None,
        };
        let trk_json = tracker.as_ref().map(|t| {
            json!({
                "id": t.id,
                "title": t.title,
                "slug": t.cached_slug,
                "cached_slug": t.cached_slug,
                "path": format!("/suivi/{}", t.cached_slug),
            })
        });
        comments_json.push(json!({
            "id": c.id,
            "node_id": c.node_id,
            "title": c.title,
            "body": c.body,
            "created_at": c.created_at.map(|t| t.to_string()),
            "updated_at": c.updated_at.map(|t| t.to_string()),
            "user": user.as_ref().map(|u| user_to_json(u, &ctx.public_url)),
            "node": {
                "id": c.node_id,
                "content": trk_json,
            }
        }));
    }

    render_format(
        "trackers.comments_atom",
        "application/atom+xml; charset=utf-8",
        &ctx,
        json!({
            "controller_name": "trackers",
            "action_name": "comments",
            "current_path": request.path(),
            "root_url": format!("{}/suivi", ctx.public_url),
            "comments": comments_json,
        }),
    )
}

pub async fn trackers_new(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    let categories = Category::ordered().await.unwrap_or_default();
    ctx.titles = vec!["Proposer une entrée dans le suivi".to_string(), "LinuxFr.org".to_string()];

    render_view(
        "trackers.new",
        &ctx,
        json!({
            "controller_name": "trackers",
            "action_name": "new",
            "current_path": request.path(),
            "tracker": {
                "new_record": true,
                "persisted": false,
                "title": "",
                "category_id": Value::Null,
                "wiki_body": "",
                "pot_de_miel": "",
            },
            "categories": categories,
            "preview_mode": false,
        }),
    )
}

pub async fn trackers_create(request: Request) -> laravel::Result<Response> {
    let form: TrackerSubmitForm = parse_form_input(&request);
    if !form.tracker.pot_de_miel.trim().is_empty() {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }

    let auth = current_account(&request).await?;
    let title = form.tracker.title.trim().to_string();
    let wiki_body = form.tracker.wiki_body.clone();
    let category_id = form.tracker.category_id.trim().parse::<i32>().ok();
    let preview_mode = form.commit == "Prévisualiser";

    let mut errors: Vec<String> = Vec::new();
    let cat = match category_id {
        Some(cid) => Category::find(cid).await?,
        None => None,
    };
    if cat.is_none() {
        errors.push("La catégorie sélectionnée est invalide".to_string());
    }
    if title.is_empty() || title.chars().count() > Tracker::MAX_TITLE_LEN {
        errors.push("Le titre doit être renseigné (100 caractères max)".to_string());
    }
    let slug_candidate = slugify(&title);
    if Tracker::RESERVED_WORDS.contains(&slug_candidate.as_str()) {
        errors.push("Ce titre utilise un mot réservé".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("La description ne peut pas être vide".to_string());
    }

    let mut ctx = build_layout_context(&request).await?;
    let pctx = PipelineContext::default();
    let rendered_body = pipeline::render_async(&wiki_body, &pctx).await;

    if !preview_mode && errors.is_empty() {
        let cat = cat.unwrap();
        let slug = unique_slug("trackers", &slug_candidate).await;
        let trunc = lf_truncate(&rendered_body, 0);
        let now = Timestamp::now();
        let user_id = auth
            .as_ref()
            .and_then(|a| a.account.user_id)
            .unwrap_or(User::ANONYMOUS_USER_ID);

        let cid = cat.id;
        let tid = db::query!(
            "INSERT INTO trackers (state, title, cached_slug, category_id, body, wiki_body, truncated_body, created_at, updated_at) \
             VALUES ('opened', {title}, {slug}, {cid}, {rendered_body}, {wiki_body}, {trunc}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        record_friendly_slug("Tracker", tid, &slug).await;
        let _ = insert_node_for_content("Tracker", tid, user_id, true, 0).await?;

        if let Ok(session) = request.session() {
            session.flash("notice", "Votre entrée a bien été créée dans le suivi");
        }
        return Ok(Redirect::to(format!("/suivi/{slug}")).into_response());
    }

    let categories = Category::ordered().await.unwrap_or_default();
    let user_val = auth
        .as_ref()
        .and_then(|a| a.user.as_ref())
        .map(|u| user_to_json(u, &ctx.public_url));
    ctx.titles = vec!["Proposer une entrée dans le suivi".to_string(), "LinuxFr.org".to_string()];

    render_view(
        "trackers.new",
        &ctx,
        json!({
            "controller_name": "trackers",
            "action_name": "new",
            "current_path": request.path(),
            "tracker": {
                "new_record": true,
                "persisted": false,
                "title": title,
                "category_id": category_id,
                "category": cat,
                "category_title": cat.as_ref().map(|c| c.title.as_str()).unwrap_or(""),
                "state": "opened",
                "state_name": "ouverte",
                "wiki_body": wiki_body,
                "body": rendered_body,
                "pot_de_miel": "",
                "user": user_val,
                "errors": errors,
                "valid": errors.is_empty(),
            },
            "categories": categories,
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn trackers_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let (slug, ext) = strip_format(&raw_id, &["md"]);
    let md = request_wants_md(&request, ext);
    let Some(tracker) = find_tracker_by_param(slug).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("Tracker", tracker.id).await? else {
        return Ok(error_404());
    };

    let mut ctx = build_layout_context(&request).await?;
    let is_public = node.public;
    let is_amr = ctx.current_account.as_ref().is_some_and(|a| a.account.is_amr());
    if !is_public && !is_amr {
        return Ok(error_403());
    }

    let canonical_path = if md {
        format!("/suivi/{}.md", tracker.cached_slug)
    } else {
        format!("/suivi/{}", tracker.cached_slug)
    };
    if request.path() != canonical_path {
        return Ok(Redirect::to(canonical_path).permanent().into_response());
    }

    if !md {
        if let Some(ref acc) = ctx.current_account {
            mark_node_read(node.id, acc.account.id).await;
        }
        if !is_public && !ctx.flash.contains_key("alert") {
            ctx.flash.insert(
                "alert".to_string(),
                "Attention, cette entrée de suivi a été supprimée et n’est visible que par l’équipe d'administration"
                    .to_string(),
            );
        }
    }

    let Some(mut item) = build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, true).await else {
        return Ok(error_404());
    };
    let node_content_val = item.get("node").and_then(|n| n.get("content")).cloned().unwrap_or_default();
    let threads = load_comment_threads_json(node.id, &node_content_val, ctx.current_account.as_ref(), &ctx.public_url).await?;
    if let Some(obj) = item.as_object_mut() {
        obj.insert("wiki_body".into(), json!(tracker.wiki_body));
        obj.insert(
            "can_destroy".into(),
            json!(ctx.current_account.as_ref().is_some_and(|a| tracker.destroyable_by(&a.account))),
        );
        if let Some(node_obj) = obj.get_mut("node").and_then(Value::as_object_mut) {
            node_obj.insert("threads".into(), json!(threads));
        }
    }

    let mut resp = if md {
        render_format(
            "trackers.show_md",
            "text/markdown; charset=utf-8",
            &ctx,
            json!({
                "controller_name": "trackers",
                "action_name": "show",
                "current_path": request.path(),
                "tracker": item,
            }),
        )?
    } else {
        ctx.titles = vec![tracker.title.clone(), "Suivi".to_string(), "LinuxFr.org".to_string()];
        ctx.description = tracker.title.clone();
        render_view(
            "trackers.show",
            &ctx,
            json!({
                "controller_name": "trackers",
                "action_name": "show",
                "current_path": request.path(),
                "tracker": item,
            }),
        )?
    };
    resp.headers_mut().insert(
        header::LINK,
        format!("<{}/suivi/{}>; rel=\"canonical\"", ctx.public_url, tracker.cached_slug)
            .parse()
            .unwrap_or_else(|_| header::HeaderValue::from_static("")),
    );
    Ok(resp)
}

pub async fn trackers_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(tracker) = find_tracker_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("Tracker", tracker.id).await? else {
        return Ok(error_404());
    };
    if !tracker.updatable_by(&auth.account, node.user_id) {
        return Ok(error_403());
    }

    let mut ctx = build_layout_context(&request).await?;
    let categories = Category::ordered().await.unwrap_or_default();
    let tracker_admins = load_tracker_admins().await;
    let assigned_default = tracker.assigned_to_user_id.or(auth.account.user_id);

    ctx.titles = vec![format!("Modifier « {} »", tracker.title), "LinuxFr.org".to_string()];
    render_view(
        "trackers.edit",
        &ctx,
        json!({
            "controller_name": "trackers",
            "action_name": "edit",
            "current_path": request.path(),
            "tracker": {
                "id": tracker.id,
                "new_record": false,
                "persisted": true,
                "slug": tracker.cached_slug,
                "cached_slug": tracker.cached_slug,
                "title": tracker.title,
                "category_id": tracker.category_id,
                "state": tracker.state,
                "state_name": tracker.state.state_name(),
                "assigned_to_user_id": assigned_default,
                "wiki_body": tracker.wiki_body,
                "body": tracker.body,
                "can_destroy": tracker.destroyable_by(&auth.account),
            },
            "categories": categories,
            "tracker_admins": tracker_admins,
            "preview_mode": true,
        }),
    )
}

pub async fn trackers_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(tracker) = find_tracker_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("Tracker", tracker.id).await? else {
        return Ok(error_404());
    };
    if !tracker.updatable_by(&auth.account, node.user_id) {
        return Ok(error_403());
    }

    let form: TrackerSubmitForm = parse_form_input(&request);
    let title = form.tracker.title.trim().to_string();
    let wiki_body = form.tracker.wiki_body.clone();
    let category_id = form.tracker.category_id.trim().parse::<i32>().unwrap_or(tracker.category_id);
    let new_state = parse_tracker_state(&form.tracker.state).unwrap_or(tracker.state);
    let assigned_to_user_id = if auth.account.is_tracker_admin() {
        let raw_a = form.tracker.assigned_to_user_id.trim();
        if raw_a.is_empty() { None } else { raw_a.parse::<i32>().ok() }
    } else {
        tracker.assigned_to_user_id
    };
    let preview_mode = form.commit == "Prévisualiser";

    let mut errors: Vec<String> = Vec::new();
    let cat = Category::find(category_id).await?;
    if cat.is_none() {
        errors.push("Catégorie invalide".to_string());
    }
    if title.is_empty() || title.chars().count() > Tracker::MAX_TITLE_LEN {
        errors.push("Titre invalide".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("La description ne peut pas être vide".to_string());
    }

    let mut ctx = build_layout_context(&request).await?;
    let pctx = PipelineContext::default();
    let rendered_body = pipeline::render_async(&wiki_body, &pctx).await;

    if !preview_mode && errors.is_empty() {
        let trunc = lf_truncate(&rendered_body, 0);
        let now = Timestamp::now();
        let state_str = match new_state {
            TrackerState::Opened => "opened",
            TrackerState::Fixed => "fixed",
            TrackerState::Invalid => "invalid",
        };
        let tid = tracker.id;
        let _ = db::query!(
            "UPDATE trackers SET state = {state_str}, title = {title}, category_id = {category_id}, \
             assigned_to_user_id = {assigned_to_user_id}, body = {rendered_body}, wiki_body = {wiki_body}, \
             truncated_body = {trunc}, updated_at = {now} WHERE id = {tid}"
        )
        .update()
        .await?;
        if let Ok(session) = request.session() {
            session.flash("notice", "Entrée du suivi modifiée");
        }
        return Ok(Redirect::to(format!("/suivi/{}", tracker.cached_slug)).into_response());
    }

    if !preview_mode && !errors.is_empty() {
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette entrée de suivi".to_string());
    }
    let categories = Category::ordered().await.unwrap_or_default();
    let tracker_admins = load_tracker_admins().await;
    ctx.titles = vec![format!("Modifier « {} »", title), "LinuxFr.org".to_string()];

    render_view(
        "trackers.edit",
        &ctx,
        json!({
            "controller_name": "trackers",
            "action_name": "edit",
            "current_path": request.path(),
            "tracker": {
                "id": tracker.id,
                "new_record": false,
                "persisted": true,
                "slug": tracker.cached_slug,
                "cached_slug": tracker.cached_slug,
                "title": title,
                "category_id": category_id,
                "category": cat,
                "state": new_state,
                "state_name": new_state.state_name(),
                "assigned_to_user_id": assigned_to_user_id,
                "wiki_body": wiki_body,
                "body": rendered_body,
                "can_destroy": tracker.destroyable_by(&auth.account),
                "errors": errors,
                "valid": errors.is_empty(),
            },
            "categories": categories,
            "tracker_admins": tracker_admins,
            "preview_mode": true,
        }),
    )
}

pub async fn trackers_destroy(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(tracker) = find_tracker_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !tracker.destroyable_by(&auth.account) {
        return Ok(error_403());
    }
    if let Some(node) = find_node_for_content("Tracker", tracker.id).await? {
        let now = Timestamp::now();
        let nid = node.id;
        let _ = db::query!("UPDATE nodes SET public = 0, updated_at = {now} WHERE id = {nid}")
            .update()
            .await?;
    }
    let ctx = build_layout_context(&request).await?;
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    push_amr_board_notification(&format!(
        "L’entrée de suivi {}/suivi/{} a été supprimée par {actor_name} {}/users/{actor_slug}",
        ctx.public_url, tracker.cached_slug, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "Entrée du suivi supprimée");
    }
    Ok(Redirect::to("/suivi").into_response())
}

// =============================================================================
// 5. WikiPagesController
// =============================================================================

#[derive(Default, Deserialize)]
struct WikiPageFieldsInput {
    #[serde(default)]
    title: String,
    #[serde(default)]
    wiki_body: String,
    #[serde(default)]
    message: String,
}

#[derive(Default, Deserialize)]
struct WikiPageSubmitForm {
    #[serde(default)]
    wiki_page: WikiPageFieldsInput,
    #[serde(default)]
    commit: String,
}

pub async fn wiki_index(request: Request) -> laravel::Result<Response> {
    if request_wants_atom(&request, None) {
        return wiki_index_atom(request).await;
    }
    if let Some(hp) = WikiPage::home_page().await? {
        return Ok(Redirect::to(format!("/wiki/{}", hp.cached_slug)).into_response());
    }
    Ok(Redirect::to("/wiki/pages").into_response())
}

pub async fn wiki_index_atom(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let (raw_nodes, _) = query_public_nodes(&["WikiPage"], "created_at", None, PER_PAGE as u64, 0).await?;
    let wiki_pages = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;

    render_format(
        "wiki_pages.index_atom",
        "application/atom+xml; charset=utf-8",
        &ctx,
        json!({
            "controller_name": "wiki_pages",
            "action_name": "index",
            "current_path": request.path(),
            "root_url": format!("{}/wiki", ctx.public_url),
            "wiki_pages": wiki_pages,
        }),
    )
}

pub async fn wiki_pages_list(request: Request) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    let order = valid_order(query_param(&request, "order").as_deref());
    let page = page_param(&request);
    let offset = ((page - 1).max(0) * PER_PAGE) as u64;

    let (raw_nodes, total) = query_public_nodes(&["WikiPage"], order, None, PER_PAGE as u64, offset).await?;
    let nodes = hydrate_nodes_for_view(&raw_nodes, ctx.current_account.as_ref(), &ctx.public_url).await;
    let pagination = PaginationData::build("/wiki/pages", page, total, PER_PAGE);

    ctx.titles = vec!["Les pages du wiki".to_string(), "LinuxFr.org".to_string()];
    ctx.description = "Liste des pages du wiki de LinuxFr.org".to_string();

    render_view(
        "wiki_pages.pages",
        &ctx,
        json!({
            "controller_name": "wiki_pages",
            "action_name": "pages",
            "current_path": request.path(),
            "order": order,
            "valid_orders": VALID_ORDERS,
            "nodes": nodes,
            "pagination": pagination,
        }),
    )
}

pub async fn wiki_changes(request: Request) -> laravel::Result<Response> {
    wiki_changes_impl(request, false).await
}

pub async fn wiki_changes_atom(request: Request) -> laravel::Result<Response> {
    wiki_changes_impl(request, true).await
}

async fn wiki_changes_impl(request: Request, force_atom: bool) -> laravel::Result<Response> {
    let mut ctx = build_layout_context(&request).await?;
    let atom = force_atom || request_wants_atom(&request, None);
    let page = page_param(&request);
    let limit = PER_PAGE as u64;
    let offset = ((page - 1).max(0) * PER_PAGE) as u64;

    let total: i64 = db::query!(
        "SELECT COUNT(*) FROM wiki_versions v INNER JOIN nodes n ON n.content_type = 'WikiPage' AND n.content_id = v.wiki_page_id WHERE n.public = 1"
    )
    .scalar()
    .await?
    .unwrap_or(0);

    let versions: Vec<WikiVersion> = db::query!(
        "SELECT v.* FROM wiki_versions v INNER JOIN nodes n ON n.content_type = 'WikiPage' AND n.content_id = v.wiki_page_id \
         WHERE n.public = 1 ORDER BY v.created_at DESC LIMIT {limit} OFFSET {offset}"
    )
    .select_as::<WikiVersion>()
    .await?;

    let mut versions_json = Vec::with_capacity(versions.len());
    for v in &versions {
        let mut vj = serialize_wiki_version(v, &ctx.public_url).await;
        if let Some(wp) = WikiPage::find(v.wiki_page_id).await.ok().flatten() {
            if let Some(m) = vj.as_object_mut() {
                m.insert(
                    "wiki_page".into(),
                    json!({
                        "id": wp.id,
                        "title": wp.title,
                        "slug": wp.cached_slug,
                        "cached_slug": wp.cached_slug,
                    }),
                );
            }
        }
        versions_json.push(vj);
    }

    let pagination = PaginationData::build("/wiki/modifications", page, total, PER_PAGE);
    ctx.dont_index = true;
    ctx.titles = vec!["Les dernières modifications du wiki".to_string(), "LinuxFr.org".to_string()];

    let template = if atom {
        "wiki_pages.changes_atom"
    } else {
        "wiki_pages.changes"
    };
    let data = json!({
        "controller_name": "wiki_pages",
        "action_name": "changes",
        "current_path": request.path(),
        "root_url": format!("{}/wiki", ctx.public_url),
        "dont_index": true,
        "versions": versions_json,
        "pagination": pagination,
    });
    if atom {
        render_format(template, "application/atom+xml; charset=utf-8", &ctx, data)
    } else {
        render_view(template, &ctx, data)
    }
}

pub async fn wiki_new(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !WikiPage::editable_by(&auth.account) {
        return not_enough_karma(&ctx, "pages de wiki");
    }
    let title = query_param(&request, "title").unwrap_or_default();
    ctx.titles = vec!["Créer une page de wiki".to_string(), "LinuxFr.org".to_string()];

    render_view(
        "wiki_pages.new",
        &ctx,
        json!({
            "controller_name": "wiki_pages",
            "action_name": "new",
            "current_path": request.path(),
            "wiki_page": {
                "new_record": true,
                "persisted": false,
                "title": title,
                "wiki_body": "",
                "message": "",
            },
            "preview_mode": false,
        }),
    )
}

pub async fn wiki_create(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !WikiPage::editable_by(&auth.account) {
        return not_enough_karma(&ctx, "pages de wiki");
    }

    let form: WikiPageSubmitForm = parse_form_input(&request);
    let title = form.wiki_page.title.trim().to_string();
    let wiki_body = form.wiki_page.wiki_body.clone();
    let message = form.wiki_page.message.trim().to_string();
    let preview_mode = form.commit == "Prévisualiser";

    let mut errors: Vec<String> = Vec::new();
    if title.is_empty() || title.chars().count() > WikiPage::MAX_TITLE_LEN {
        errors.push("Le titre doit être renseigné (100 caractères max)".to_string());
    } else if WikiPage::is_reserved_title(&title) {
        errors.push("Ce titre est réservé".to_string());
    } else if WikiPage::query().filter(WikiPage::title.eq(&title)).first().await?.is_some() {
        errors.push("Une page de wiki avec ce titre existe déjà".to_string());
    }
    if wiki_body.trim().is_empty() {
        errors.push("Le contenu de la page ne peut pas être vide".to_string());
    }

    let pctx = PipelineContext::default();
    let rendered_body = pipeline::render_async(&wiki_body, &pctx).await;

    if !preview_mode && errors.is_empty() {
        let slug = unique_slug("wiki_pages", &slugify(&title)).await;
        let trunc = lf_truncate(&rendered_body, 0);
        let now = Timestamp::now();
        let user_id = auth.account.user_id.unwrap_or(User::ANONYMOUS_USER_ID);

        let wid = db::query!(
            "INSERT INTO wiki_pages (title, cached_slug, body, truncated_body, created_at, updated_at) \
             VALUES ({title}, {slug}, {rendered_body}, {trunc}, {now}, {now})"
        )
        .insert_returning_id()
        .await?
        .unwrap_or(0) as i32;

        record_friendly_slug("WikiPage", wid, &slug).await;
        let msg_opt = if message.is_empty() { None } else { Some(message.clone()) };
        let _ = db::query!(
            "INSERT INTO wiki_versions (wiki_page_id, user_id, version, message, body, created_at) \
             VALUES ({wid}, {user_id}, 1, {msg_opt}, {wiki_body}, {now})"
        )
        .insert()
        .await?;
        let _ = insert_node_for_content("WikiPage", wid, user_id, true, WikiPage::INTEREST_COEFFICIENT as i32).await?;

        if let Ok(session) = request.session() {
            session.flash("notice", "Nouvelle page de wiki créée");
        }
        return Ok(Redirect::to(format!("/wiki/{slug}")).into_response());
    }

    let user_val = auth.user.as_ref().map(|u| user_to_json(u, &ctx.public_url));
    ctx.titles = vec!["Créer une page de wiki".to_string(), "LinuxFr.org".to_string()];

    render_view(
        "wiki_pages.new",
        &ctx,
        json!({
            "controller_name": "wiki_pages",
            "action_name": "new",
            "current_path": request.path(),
            "wiki_page": {
                "new_record": true,
                "persisted": false,
                "title": title,
                "wiki_body": wiki_body,
                "body": rendered_body,
                "message": message,
                "user": user_val,
                "errors": errors,
                "valid": errors.is_empty(),
            },
            "preview_mode": preview_mode,
        }),
    )
}

pub async fn wiki_show(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let (slug, ext) = strip_format(&raw_id, &["md"]);
    let md = request_wants_md(&request, ext);

    let Some(wp) = find_wiki_page_by_param(slug).await? else {
        let ctx = build_layout_context(&request).await?;
        if ctx.current_account.is_some() {
            return Ok(Redirect::to(format!("/wiki/nouveau?title={slug}")).into_response());
        }
        let mut resp = render_view(
            "wiki_pages.not_found",
            &ctx,
            json!({
                "controller_name": "wiki_pages",
                "action_name": "show",
                "current_path": request.path(),
                "slug": slug,
            }),
        )?;
        *resp.status_mut() = StatusCode::NOT_FOUND;
        return Ok(resp);
    };

    let Some(node) = find_node_for_content("WikiPage", wp.id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    let is_public = node.public;
    let is_amr = ctx.current_account.as_ref().is_some_and(|a| a.account.is_amr());
    if !is_public && !is_amr {
        return Ok(error_403());
    }

    let canonical_path = if md {
        format!("/wiki/{}.md", wp.cached_slug)
    } else {
        format!("/wiki/{}", wp.cached_slug)
    };
    if request.path() != canonical_path {
        return Ok(Redirect::to(canonical_path).permanent().into_response());
    }

    if !md {
        if let Some(ref acc) = ctx.current_account {
            mark_node_read(node.id, acc.account.id).await;
        }
        if !is_public && !ctx.flash.contains_key("alert") {
            ctx.flash.insert(
                "alert".to_string(),
                "Attention, cette page a été supprimée et n’est visible que par l’équipe d'administration"
                    .to_string(),
            );
        }
    }

    let versions = WikiVersion::query()
        .filter(WikiVersion::wiki_page_id.eq(wp.id))
        .order_by(WikiVersion::version.desc())
        .get()
        .await
        .unwrap_or_default();
    let mut versions_json = Vec::with_capacity(versions.len());
    for v in &versions {
        versions_json.push(serialize_wiki_version(v, &ctx.public_url).await);
    }

    let Some(mut item) = build_render_item(&node, ctx.current_account.as_ref(), &ctx.public_url, true).await else {
        return Ok(error_404());
    };
    let node_content_val = item.get("node").and_then(|n| n.get("content")).cloned().unwrap_or_default();
    let threads = load_comment_threads_json(node.id, &node_content_val, ctx.current_account.as_ref(), &ctx.public_url).await?;
    if let Some(obj) = item.as_object_mut() {
        obj.insert("home_page".into(), json!(wp.is_home_page()));
        obj.insert("versions".into(), json!(versions_json));
        obj.insert(
            "can_destroy".into(),
            json!(ctx.current_account.as_ref().is_some_and(|a| wp.destroyable_by(&a.account))),
        );
        if let Some(node_obj) = obj.get_mut("node").and_then(Value::as_object_mut) {
            node_obj.insert("threads".into(), json!(threads));
        }
    }

    let mut resp = if md {
        render_format(
            "wiki_pages.show_md",
            "text/markdown; charset=utf-8",
            &ctx,
            json!({
                "controller_name": "wiki_pages",
                "action_name": "show",
                "current_path": request.path(),
                "wiki_page": item,
            }),
        )?
    } else {
        ctx.titles = vec![wp.title.clone(), "Wiki".to_string(), "LinuxFr.org".to_string()];
        ctx.description = wp.title.clone();
        render_view(
            "wiki_pages.show",
            &ctx,
            json!({
                "controller_name": "wiki_pages",
                "action_name": "show",
                "current_path": request.path(),
                "wiki_page": item,
            }),
        )?
    };
    resp.headers_mut().insert(
        header::LINK,
        format!("<{}/wiki/{}>; rel=\"canonical\"", ctx.public_url, wp.cached_slug)
            .parse()
            .unwrap_or_else(|_| header::HeaderValue::from_static("")),
    );
    Ok(resp)
}

pub async fn wiki_edit(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !WikiPage::editable_by(&auth.account) {
        return not_enough_karma(&ctx, "pages de wiki");
    }
    let Some(wp) = find_wiki_page_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let latest_body = WikiVersion::query()
        .filter(WikiVersion::wiki_page_id.eq(wp.id))
        .order_by(WikiVersion::version.desc())
        .first()
        .await?
        .and_then(|v| v.body)
        .unwrap_or_default();

    ctx.titles = vec![format!("Modifier « {} »", wp.title), "LinuxFr.org".to_string()];
    render_view(
        "wiki_pages.edit",
        &ctx,
        json!({
            "controller_name": "wiki_pages",
            "action_name": "edit",
            "current_path": request.path(),
            "wiki_page": {
                "id": wp.id,
                "new_record": false,
                "persisted": true,
                "slug": wp.cached_slug,
                "cached_slug": wp.cached_slug,
                "title": wp.title,
                "wiki_body": latest_body,
                "body": wp.body,
                "message": "",
                "can_destroy": wp.destroyable_by(&auth.account),
            },
            "preview_mode": true,
        }),
    )
}

pub async fn wiki_update(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let mut ctx = build_layout_context(&request).await?;
    if !WikiPage::editable_by(&auth.account) {
        return not_enough_karma(&ctx, "pages de wiki");
    }
    let Some(wp) = find_wiki_page_by_param(&raw_id).await? else {
        return Ok(error_404());
    };

    let form: WikiPageSubmitForm = parse_form_input(&request);
    let wiki_body = form.wiki_page.wiki_body.clone();
    let message = form.wiki_page.message.trim().to_string();
    let preview_mode = form.commit == "Prévisualiser";

    let mut errors: Vec<String> = Vec::new();
    if wiki_body.trim().is_empty() {
        errors.push("Le contenu de la page ne peut pas être vide".to_string());
    }

    let pctx = PipelineContext::default();
    let rendered_body = pipeline::render_async(&wiki_body, &pctx).await;

    if !preview_mode && errors.is_empty() {
        let trunc = lf_truncate(&rendered_body, 0);
        let now = Timestamp::now();
        let wid = wp.id;
        let next_version: i32 = db::query!(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM wiki_versions WHERE wiki_page_id = {wid}"
        )
        .scalar()
        .await?
        .unwrap_or(1);

        let user_id = auth.account.user_id.unwrap_or(User::ANONYMOUS_USER_ID);
        let msg_opt = if message.is_empty() { None } else { Some(message.clone()) };
        let _ = db::query!(
            "INSERT INTO wiki_versions (wiki_page_id, user_id, version, message, body, created_at) \
             VALUES ({wid}, {user_id}, {next_version}, {msg_opt}, {wiki_body}, {now})"
        )
        .insert()
        .await?;
        let _ = db::query!(
            "UPDATE wiki_pages SET body = {rendered_body}, truncated_body = {trunc}, updated_at = {now} WHERE id = {wid}"
        )
        .update()
        .await?;

        if let Ok(session) = request.session() {
            session.flash("notice", "Modification enregistrée");
        }
        return Ok(Redirect::to(format!("/wiki/{}", wp.cached_slug)).into_response());
    }

    if !preview_mode && !errors.is_empty() {
        ctx.flash.insert("alert".to_string(), "Impossible d’enregistrer cette page de wiki".to_string());
    }
    ctx.titles = vec![format!("Modifier « {} »", wp.title), "LinuxFr.org".to_string()];
    render_view(
        "wiki_pages.edit",
        &ctx,
        json!({
            "controller_name": "wiki_pages",
            "action_name": "edit",
            "current_path": request.path(),
            "wiki_page": {
                "id": wp.id,
                "new_record": false,
                "persisted": true,
                "slug": wp.cached_slug,
                "cached_slug": wp.cached_slug,
                "title": wp.title,
                "wiki_body": wiki_body,
                "body": rendered_body,
                "message": message,
                "can_destroy": wp.destroyable_by(&auth.account),
                "errors": errors,
                "valid": errors.is_empty(),
            },
            "preview_mode": true,
        }),
    )
}

pub async fn wiki_destroy(Params(raw_id): Params<String>, request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let Some(wp) = find_wiki_page_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    if !wp.destroyable_by(&auth.account) {
        return Ok(error_403());
    }
    if let Some(node) = find_node_for_content("WikiPage", wp.id).await? {
        let now = Timestamp::now();
        let nid = node.id;
        let _ = db::query!("UPDATE nodes SET public = 0, updated_at = {now} WHERE id = {nid}")
            .update()
            .await?;
    }
    let ctx = build_layout_context(&request).await?;
    let actor_name = auth.user.as_ref().map(|u| u.display_name()).unwrap_or(&auth.account.login);
    let actor_slug = auth.user.as_ref().map(|u| u.cached_slug.as_str()).unwrap_or("0");
    push_amr_board_notification(&format!(
        "La page wiki {}/wiki/{} a été supprimée par {actor_name} {}/users/{actor_slug}",
        ctx.public_url, wp.cached_slug, ctx.public_url
    ))
    .await;
    if let Ok(session) = request.session() {
        session.flash("notice", "Page de wiki supprimée");
    }
    let home_target = WikiPage::home_page()
        .await?
        .map(|h| format!("/wiki/{}", h.cached_slug))
        .unwrap_or_else(|| "/wiki/pages".to_string());
    Ok(Redirect::to(home_target).into_response())
}

pub async fn wiki_revision(
    Params((raw_id, rev)): Params<(String, i32)>,
    request: Request,
) -> laravel::Result<Response> {
    let Some(wp) = find_wiki_page_by_param(&raw_id).await? else {
        return Ok(error_404());
    };
    let Some(node) = find_node_for_content("WikiPage", wp.id).await? else {
        return Ok(error_404());
    };
    let mut ctx = build_layout_context(&request).await?;
    let is_public = node.public;
    let is_amr = ctx.current_account.as_ref().is_some_and(|a| a.account.is_amr());
    if !is_public && !is_amr {
        return Ok(error_403());
    }

    let Some(version) = WikiVersion::query()
        .filter(WikiVersion::wiki_page_id.eq(wp.id) & WikiVersion::version.eq(Some(rev)))
        .first()
        .await?
    else {
        return Ok(error_404());
    };

    let prev = WikiVersion::query()
        .filter(WikiVersion::wiki_page_id.eq(wp.id) & WikiVersion::version.lt(Some(rev)))
        .order_by(WikiVersion::version.desc())
        .first()
        .await?;
    let next = WikiVersion::query()
        .filter(WikiVersion::wiki_page_id.eq(wp.id) & WikiVersion::version.gt(Some(rev)))
        .order_by(WikiVersion::version.asc())
        .first()
        .await?;

    let diff = diff_wiki_version(prev.as_ref().and_then(|p| p.body.as_deref()), version.body.as_deref());
    let mut version_json = serialize_wiki_version(&version, &ctx.public_url).await;
    if let Some(m) = version_json.as_object_mut() {
        m.insert(
            "higher_item".into(),
            prev.as_ref().map(|p| json!({ "version": p.version })).unwrap_or(Value::Null),
        );
        m.insert(
            "lower_item".into(),
            next.as_ref().map(|n| json!({ "version": n.version })).unwrap_or(Value::Null),
        );
    }

    ctx.dont_index = true;
    ctx.titles = vec![
        format!("{} (révision {})", wp.title, rev),
        "Wiki".to_string(),
        "LinuxFr.org".to_string(),
    ];

    render_view(
        "wiki_pages.revision",
        &ctx,
        json!({
            "controller_name": "wiki_pages",
            "action_name": "revision",
            "current_path": request.path(),
            "dont_index": true,
            "wiki_page": {
                "id": wp.id,
                "title": wp.title,
                "slug": wp.cached_slug,
                "cached_slug": wp.cached_slug,
            },
            "version": version_json,
            "diff_html": diff.body,
        }),
    )
}

// =============================================================================
// 6. BoardsController
// =============================================================================

async fn load_board_entries(board_type: BoardType, object_id: Option<i32>, public_url: &str) -> Vec<Value> {
    let chan_key = BoardMessage::chan_key(board_type, object_id);
    let Ok(mut conn) = redis::default_connection() else {
        return Vec::new();
    };
    let ids: Vec<String> = conn
        .lrange(&chan_key, 0, (BoardMessage::NB_MSG_PER_CHAN - 1) as isize)
        .await
        .unwrap_or_default();

    let tz = TimeZone::get("Europe/Paris").unwrap_or_else(|_| TimeZone::UTC);
    let today = laravel::time::today();
    let mut out = Vec::with_capacity(ids.len());

    for id_str in ids {
        let Ok(mid) = id_str.parse::<i64>() else { continue };
        let msg_key = BoardMessage::msg_key(mid);
        let values: std::collections::HashMap<String, String> =
            conn.hgetall(&msg_key).await.unwrap_or_default();
        if values.is_empty() {
            continue;
        }
        let bm = BoardMessage::from_redis_hash(mid, board_type, object_id, &values);
        let ts = Timestamp::from_second(bm.created_at).unwrap_or_else(|_| Timestamp::now());
        let zdt = ts.to_zoned_datetime(tz.clone());
        let norloge = format!("{:02}:{:02}:{:02}", zdt.hour(), zdt.minute(), zdt.second());
        let created_ts = format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}",
            zdt.year(),
            zdt.month(),
            zdt.day(),
            zdt.hour(),
            zdt.minute(),
            zdt.second()
        );
        let created_at_today = zdt.date() == today;
        let user_link = match bm.user_url.as_deref() {
            Some(url) if !url.is_empty() => format!("<a href=\"{url}\">{}</a>", bm.user_name),
            _ => bm.user_name.clone(),
        };
        let avatar_url = format!("{public_url}/images/default-avatar.svg");
        let user_agent_clean = bm.user_agent.replace(['\t', '\n', '\r'], " ");
        let message_clean = bm.message.replace(['\t', '\n', '\r'], " ");

        out.push(json!({
            "id": mid,
            "user_name": bm.user_name,
            "user_url": bm.user_url,
            "user_link": user_link,
            "user_agent": bm.user_agent,
            "user_agent_clean": user_agent_clean,
            "avatar_url": avatar_url,
            "message": bm.message,
            "message_clean": message_clean,
            "created_at": ts.to_string(),
            "created_at_timestamp": created_ts,
            "norloge": norloge,
            "created_at_today": created_at_today,
        }));
    }
    out
}

pub async fn boards_show(request: Request) -> laravel::Result<Response> {
    match query_param(&request, "format").as_deref() {
        Some("xml") => return boards_show_xml(request).await,
        Some("tsv") => return boards_show_tsv(request).await,
        _ => {}
    }
    let mut ctx = build_layout_context(&request).await?;
    let boards = load_board_entries(BoardType::Free, None, &ctx.public_url).await;
    ctx.titles = vec!["Tribune".to_string(), "LinuxFr.org".to_string()];
    ctx.description = "Tribune libre de LinuxFr.org".to_string();

    render_view(
        "boards.show",
        &ctx,
        json!({
            "controller_name": "boards",
            "action_name": "show",
            "current_path": request.path(),
            "boards": boards,
            "board_chan": BoardMessage::chan_key(BoardType::Free, None),
            "board_object_type": "free",
            "board_object_id": "",
            "board_free_type": "free",
        }),
    )
}

pub async fn boards_show_xml(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let boards = load_board_entries(BoardType::Free, None, &ctx.public_url).await;
    render_format(
        "boards.show_xml",
        "application/xml; charset=utf-8",
        &ctx,
        json!({
            "controller_name": "boards",
            "action_name": "show",
            "current_path": request.path(),
            "boards": boards,
        }),
    )
}

pub async fn boards_show_tsv(request: Request) -> laravel::Result<Response> {
    let ctx = build_layout_context(&request).await?;
    let boards = load_board_entries(BoardType::Free, None, &ctx.public_url).await;
    render_format(
        "boards.show_tsv",
        "text/tab-separated-values; charset=utf-8",
        &ctx,
        json!({
            "controller_name": "boards",
            "action_name": "show",
            "current_path": request.path(),
            "boards": boards,
        }),
    )
}

#[derive(Default, Deserialize)]
struct BoardFieldsInput {
    #[serde(default)]
    object_type: String,
    #[serde(default)]
    object_id: String,
    #[serde(default)]
    message: String,
}

#[derive(Default, Deserialize)]
struct BoardCreateForm {
    #[serde(default)]
    board: BoardFieldsInput,
}

pub async fn boards_create(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };

    let form: BoardCreateForm = parse_form_input(&request);
    let obj_type = match form.board.object_type.trim().to_ascii_lowercase().as_str() {
        "0" | "" | "free" => BoardType::Free,
        "writing" | "1" => BoardType::Writing,
        "amr" | "2" => BoardType::Amr,
        "news" | "3" => BoardType::News,
        other => BoardType::from_str_name(other).unwrap_or(BoardType::Free),
    };
    let object_id = form.board.object_id.trim().parse::<i32>().ok();
    let news = if obj_type == BoardType::News {
        if let Some(nid) = object_id {
            News::find(nid).await?
        } else {
            None
        }
    } else {
        None
    };

    let plonked = redis::exists(format!("plonk/{}", auth.account.id))
        .await
        .unwrap_or(false);
    if !BoardMessage::creatable_by(obj_type, Some(&auth.account), news.as_ref(), plonked) {
        return Ok(error_403());
    }

    let raw_msg = form.board.message.trim();
    if !raw_msg.is_empty() {
        let user_name = match obj_type {
            BoardType::Free => auth.account.login.clone(),
            _ => auth
                .user
                .as_ref()
                .map(|u| u.display_name().to_string())
                .unwrap_or_else(|| auth.account.login.clone()),
        };
        let user_url = auth
            .user
            .as_ref()
            .map(|u| format!("/users/{}", u.cached_slug))
            .unwrap_or_default();
        let ua = request.header("user-agent").unwrap_or("");
        let clean_msg = BoardMessage::remove_control_chars(raw_msg);
        let clean_ua = BoardMessage::remove_control_chars(ua);
        let now_ts = Timestamp::now().as_second().to_string();

        if let Ok(mut conn) = redis::default_connection() {
            if let Ok(msg_id) = conn.incr::<_, _, i64>(BoardMessage::ID_COUNTER_KEY, 1i64).await {
                let msg_key = BoardMessage::msg_key(msg_id);
                let chan_key = BoardMessage::chan_key(obj_type, object_id);
                let _: Result<(), _> = conn
                    .hset_multiple(
                        &msg_key,
                        &[
                            ("msg", clean_msg.as_str()),
                            ("ua", clean_ua.as_str()),
                            ("user", user_name.as_str()),
                            ("url", user_url.as_str()),
                            ("date", now_ts.as_str()),
                        ],
                    )
                    .await;
                let _: Result<usize, _> = conn.lpush(&chan_key, msg_id.to_string()).await;
                let overflow: Vec<String> = conn
                    .lrange(&chan_key, BoardMessage::NB_MSG_PER_CHAN as isize, -1)
                    .await
                    .unwrap_or_default();
                for old_id in overflow {
                    if let Ok(oid) = old_id.parse::<i64>() {
                        let _: Result<usize, _> = conn.del(BoardMessage::msg_key(oid)).await;
                    }
                }
                let _: Result<(), _> = conn
                    .ltrim(&chan_key, 0, (BoardMessage::NB_MSG_PER_CHAN - 1) as isize)
                    .await;
            }
        }
        if let Some(ref n) = news {
            if let Ok(Some(node)) = find_node_for_content("News", n.id).await {
                mark_node_read(node.id, auth.account.id).await;
            }
        }
    }

    let fmt = query_param(&request, "format").unwrap_or_default();
    if request.ajax() || matches!(fmt.as_str(), "js" | "xml" | "tsv") || wants_json(&request) {
        return Ok(StatusCode::CREATED.into_response());
    }
    Ok(redirect_back(&request, "/").into_response())
}

// =============================================================================
// 7. DashboardController
// =============================================================================

async fn latest_answer_for_node(
    node_id: i32,
    viewer: &AuthenticatedAccount,
) -> Option<Value> {
    let latest: Option<Comment> = db::query!(
        "SELECT * FROM comments WHERE node_id = {node_id} AND state = 'published' ORDER BY created_at DESC LIMIT 1"
    )
    .select_one_as::<Comment>()
    .await
    .ok()
    .flatten();
    let c = latest?;
    let last_read_ts: Option<i64> = redis::get(Node::reading_redis_key(node_id, viewer.account.id))
        .await
        .ok()
        .flatten()
        .and_then(|s| s.parse().ok());
    let read_by_current = match (last_read_ts, c.created_at) {
        (Some(r), Some(ct)) => r >= ct.as_second(),
        _ => false,
    };
    Some(json!({
        "id": c.id,
        "created_at": c.created_at.map(|t| t.to_string()),
        "read_by_current": read_by_current,
    }))
}

pub async fn dashboard_index(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };

    // Reset answers notifications (`$redis.del "dashboard/#{account.id}"`)
    if let Ok(mut conn) = redis::default_connection() {
        let _: Result<usize, _> = conn.del(format!("dashboard/{}", auth.account.id)).await;
    }

    let mut ctx = build_layout_context(&request).await?;
    ctx.has_answers = false;
    let self_answer = query_param(&request, "self").as_deref() == Some("1");
    let email = auth.account.email.clone();
    let user_id = auth.account.user_id.unwrap_or(0);

    // Candidate & draft news matching author_email
    let draft_rows = News::query()
        .filter(News::author_email.eq(email.clone()) & News::state.eq(NewsState::Draft))
        .order_by(News::created_at.desc())
        .get()
        .await?;
    let candidate_rows = News::query()
        .filter(News::author_email.eq(email) & News::state.eq(NewsState::Candidate))
        .order_by(News::created_at.desc())
        .get()
        .await?;

    let mut drafts = Vec::with_capacity(draft_rows.len());
    for n in draft_rows {
        let sec = Section::find(n.section_id).await.ok().flatten();
        drafts.push(json!({
            "id": n.id,
            "title": n.title,
            "slug": n.cached_slug,
            "cached_slug": n.cached_slug,
            "created_at": n.created_at.map(|t| t.to_string()),
            "section": sec.map(|s| json!({ "id": s.id, "title": s.title })),
        }));
    }

    let mut candidates = Vec::with_capacity(candidate_rows.len());
    for n in candidate_rows {
        let sec = Section::find(n.section_id).await.ok().flatten();
        let node = find_node_for_content("News", n.id).await.ok().flatten();
        candidates.push(json!({
            "id": n.id,
            "title": n.title,
            "slug": n.cached_slug,
            "cached_slug": n.cached_slug,
            "created_at": n.created_at.map(|t| t.to_string()),
            "section": sec.map(|s| json!({ "id": s.id, "title": s.title })),
            "node": node.map(|nd| json!({ "id": nd.id, "created_at": nd.created_at.map(|t| t.to_string()) })),
        }));
    }

    // Recent user comments
    let comment_rows: Vec<Comment> = if self_answer {
        db::query!(
            "SELECT * FROM comments WHERE user_id = {user_id} AND state = 'published' ORDER BY created_at DESC LIMIT 30"
        )
        .select_as::<Comment>()
        .await?
    } else {
        db::query!(
            "SELECT * FROM comments WHERE user_id = {user_id} AND state = 'published' AND answered_to_self = 0 ORDER BY created_at DESC LIMIT 30"
        )
        .select_as::<Comment>()
        .await?
    };

    let mut comments = Vec::with_capacity(comment_rows.len());
    for c in comment_rows {
        let Some(node) = Node::find(c.node_id).await.ok().flatten() else {
            continue;
        };
        let rendered = build_render_item(&node, Some(&auth), &ctx.public_url, false).await;
        let content_summary = rendered
            .as_ref()
            .and_then(|v| v.get("node").and_then(|n| n.get("content")))
            .cloned()
            .unwrap_or_default();
        let ctype = node.content_type.as_ref().map(|m| m.name()).unwrap_or("");
        let latest_answer = latest_answer_for_node(c.node_id, &auth).await;
        let nb_answers: i64 = match c.materialized_path.as_deref() {
            Some(mp) => {
                let prefix = format!("{mp}.%");
                let nid = c.node_id;
                db::query!(
                    "SELECT COUNT(*) FROM comments WHERE node_id = {nid} AND state = 'published' AND materialized_path LIKE {prefix}"
                )
                .scalar()
                .await
                .ok()
                .flatten()
                .unwrap_or(0)
            }
            None => 0,
        };
        comments.push(json!({
            "id": c.id,
            "node_id": c.node_id,
            "title": c.title,
            "created_at": c.created_at.map(|t| t.to_string()),
            "bound_score": c.bound_score(),
            "nb_answers": nb_answers,
            "content_type": ctype,
            "content": content_summary,
            "latest_answer": latest_answer,
            "node": {
                "id": c.node_id,
                "content": content_summary,
            }
        }));
    }

    // Recent user nodes (News, Diary, Bookmark, Post, Poll, WikiPage)
    let (raw_user_nodes, _) = query_public_nodes(
        &["News", "Diary", "Bookmark", "Post", "Poll", "WikiPage"],
        "created_at",
        Some(user_id),
        10,
        0,
    )
    .await?;
    let mut nodes = Vec::with_capacity(raw_user_nodes.len());
    for n in &raw_user_nodes {
        if let Some(mut item) = build_render_item(n, Some(&auth), &ctx.public_url, false).await {
            let latest_answer = latest_answer_for_node(n.id, &auth).await;
            let node_inner = item.get("node").cloned().unwrap_or_default();
            let ctype = item.get("content_type").and_then(Value::as_str).unwrap_or("").to_string();
            let read_status = node_inner.get("read_status").cloned().unwrap_or(Value::Null);
            let comments_count = node_inner.get("comments_count").cloned().unwrap_or(json!(0));
            let score = node_inner.get("score").cloned().unwrap_or(json!(0));
            let item_clone = item.clone();
            if let Some(m) = item.as_object_mut() {
                m.insert("content".into(), item_clone);
                m.insert("content_type".into(), json!(ctype));
                m.insert("read_status".into(), read_status);
                m.insert("comments_count".into(), comments_count);
                m.insert("score".into(), score);
                m.insert("latest_answer".into(), latest_answer.unwrap_or(Value::Null));
            }
            nodes.push(item);
        }
    }

    // Recent user trackers
    let (raw_user_trackers, _) =
        query_public_nodes(&["Tracker"], "created_at", Some(user_id), 10, 0).await?;
    let mut trackers = Vec::with_capacity(raw_user_trackers.len());
    for n in &raw_user_trackers {
        if let Some(mut item) = build_render_item(n, Some(&auth), &ctx.public_url, false).await {
            let latest_answer = latest_answer_for_node(n.id, &auth).await;
            let comments_count = item
                .get("node")
                .and_then(|nd| nd.get("comments_count"))
                .cloned()
                .unwrap_or(json!(0));
            if let Some(m) = item.as_object_mut() {
                m.insert("comments_count".into(), comments_count);
                m.insert("latest_answer".into(), latest_answer.unwrap_or(Value::Null));
            }
            trackers.push(item);
        }
    }

    ctx.titles = vec!["Votre tableau de bord".to_string(), "LinuxFr.org".to_string()];
    render_view(
        "dashboard.index",
        &ctx,
        json!({
            "controller_name": "dashboard",
            "action_name": "index",
            "current_path": request.path(),
            "self_answer": self_answer,
            "drafts": drafts,
            "candidates": candidates,
            "nodes": nodes,
            "comments": comments,
            "trackers": trackers,
        }),
    )
}

pub async fn dashboard_answers(request: Request) -> laravel::Result<Response> {
    let auth = match require_account(&request).await {
        Ok(a) => a,
        Err(redir) => return Ok(redir.into_response()),
    };
    let node_ids: Vec<String> = if let Ok(mut conn) = redis::default_connection() {
        conn.smembers(format!("dashboard/{}", auth.account.id))
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(Json(json!({ "node_ids": node_ids })).into_response())
}
