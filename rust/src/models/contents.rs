use std::fmt;
use std::sync::LazyLock;

use laravel::db;
use laravel::model::{BelongsTo, BelongsToMany, HasMany, MorphTo, MorphType, model, morph};
use laravel::time::Timestamp;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::accounts::{Account, User};
use super::community::{Bookmark, Diary, Forum, Poll, Post, Tracker, WikiPage};
use super::redaction::{News, Section};

/// All seven concrete `Content` subclasses in LinuxFr.org (`app/models/content.rb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ContentKind {
    News,
    Diary,
    Post,
    Poll,
    WikiPage,
    Tracker,
    Bookmark,
}

impl ContentKind {
    /// All seven content kinds in canonical order.
    pub const ALL: [Self; 7] = [
        Self::News,
        Self::Diary,
        Self::Post,
        Self::Poll,
        Self::WikiPage,
        Self::Tracker,
        Self::Bookmark,
    ];

    /// Default content kinds displayed on the home page (`HomeController::DEFAULT_TYPES`).
    pub const DEFAULT_HOME_TYPES: [Self; 2] = [Self::News, Self::Poll];

    /// Database `nodes.content_type` string value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::News => "News",
            Self::Diary => "Diary",
            Self::Post => "Post",
            Self::Poll => "Poll",
            Self::WikiPage => "WikiPage",
            Self::Tracker => "Tracker",
            Self::Bookmark => "Bookmark",
        }
    }

    /// Parses a `nodes.content_type` value.
    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "News" => Some(Self::News),
            "Diary" => Some(Self::Diary),
            "Post" => Some(Self::Post),
            "Poll" => Some(Self::Poll),
            "WikiPage" => Some(Self::WikiPage),
            "Tracker" => Some(Self::Tracker),
            "Bookmark" => Some(Self::Bookmark),
            _ => None,
        }
    }

    /// Localized French label (`self.type` in each Ruby content model).
    #[must_use]
    pub const fn french_label(self) -> &'static str {
        match self {
            Self::News => "Dépêche",
            Self::Diary => "Journal",
            Self::Post => "Forum",
            Self::Poll => "Sondage",
            Self::WikiPage => "Page wiki",
            Self::Tracker => "Suivi",
            Self::Bookmark => "Lien",
        }
    }

    /// Interest score coefficient used by `Node#compute_interest`.
    #[must_use]
    pub const fn interest_coefficient(self) -> i64 {
        match self {
            Self::Poll => 12,
            Self::WikiPage => 4,
            Self::News | Self::Diary | Self::Post | Self::Tracker | Self::Bookmark => 2,
        }
    }

    /// Table name for preference mapping (`content_type.tableize`).
    #[must_use]
    pub const fn table_name(self) -> &'static str {
        match self {
            Self::News => "news",
            Self::Diary => "diaries",
            Self::Post => "posts",
            Self::Poll => "polls",
            Self::WikiPage => "wiki_pages",
            Self::Tracker => "trackers",
            Self::Bookmark => "bookmarks",
        }
    }
}

/// Polymorphic target of `nodes.content_type` / `nodes.content_id`.
#[morph]
pub enum NodeContent {
    News(News),
    Diary(Diary),
    Post(Post),
    Poll(Poll),
    WikiPage(WikiPage),
    Tracker(Tracker),
    Bookmark(Bookmark),
}

/// Polymorphic target of `friendly_id_slugs.sluggable_type` / `sluggable_id`.
#[morph]
pub enum Sluggable {
    News(News),
    Diary(Diary),
    Post(Post),
    Poll(Poll),
    WikiPage(WikiPage),
    Tracker(Tracker),
    Bookmark(Bookmark),
    User(User),
    Section(Section),
    Forum(Forum),
}

/// Reading status returned by `Node#read_status` (`app/models/node.rb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadStatus {
    NotRead,
    NoComments,
    Read,
    UnreadComments(i64),
}

/// Board status returned by `Node#board_status` (`app/models/node.rb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoardStatus {
    NotRead,
    NewBoard,
    Read,
}

/// Shared metadata wrapper attached to every content item (`nodes` table).
#[model(table = "nodes")]
pub struct Node {
    pub id: i32,
    pub content_id: Option<i32>,
    pub content_type: Option<MorphType<NodeContent>>,
    pub user_id: Option<i32>,
    #[default]
    pub public: bool,
    #[default]
    pub cc_licensed: bool,
    #[default]
    pub score: i32,
    #[default]
    pub interest: i32,
    #[default]
    pub comments_count: i32,
    pub last_commented_at: Option<Timestamp>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
    #[morph_to]
    pub content: MorphTo<Option<NodeContent>>,
    #[has_many]
    pub comments: HasMany<Comment>,
    #[has_many]
    pub taggings: HasMany<Tagging>,
    #[belongs_to_many(table = "taggings", foreign_join_key = "node_id", related_join_key = "tag_id")]
    pub tags: BelongsToMany<Tag>,
}

impl Node {
    pub const PAGINATES_PER: u64 = 15;
    pub const VOTE_TTL_SECONDS: u64 = 7_776_000; // 3 months
    pub const READING_TTL_SECONDS: u64 = 7_776_000; // 3 months
    pub const PPP_REDIS_KEY: &'static str = "nodes/ppp";

    /// Returns the `ContentKind` of this node, if set.
    #[must_use]
    pub fn content_kind(&self) -> Option<ContentKind> {
        self.content_type
            .and_then(|morph| ContentKind::from_str_name(morph.name()))
    }

    /// Computes `interest = score * coeff + UNIX_TIMESTAMP(created_at) / 1000`.
    #[must_use]
    pub fn compute_interest_value(score: i32, coeff: i64, created_at: Timestamp) -> i32 {
        let value = i64::from(score) * coeff + created_at.as_second() / 1000;
        i32::try_from(value).unwrap_or(i32::MAX)
    }

    /// Updates `nodes.interest` in SQL using `Node#compute_interest`'s formula.
    pub async fn recompute_interest_in_db(node_id: i32, coeff: i64) -> laravel::Result<u64> {
        db::query!(
            "UPDATE nodes SET interest = (score * {coeff} + UNIX_TIMESTAMP(created_at) / 1000) WHERE id = {node_id}"
        )
        .update()
        .await
    }

    /// Returns whether the node is too old (> 3 months ≈ 90 days) for new comments (`Content#too_old_for_comments?`).
    #[must_use]
    pub fn is_too_old_for_comments(&self, now: Timestamp) -> bool {
        let Some(created_at) = self.created_at else {
            return false;
        };
        now.as_second() - created_at.as_second() > 90 * 86_400
    }

    /// Returns the sitemap change frequency (`Content#changefreq`).
    #[must_use]
    pub fn sitemap_changefreq(&self, now: Timestamp) -> &'static str {
        let Some(created_at) = self.created_at else {
            return "yearly";
        };
        let age_secs = now.as_second() - created_at.as_second();
        if age_secs < 86_400 {
            "hourly"
        } else if age_secs < 3 * 86_400 {
            "daily"
        } else if age_secs < 90 * 86_400 {
            "monthly"
        } else {
            "yearly"
        }
    }

    /// Checks whether `account` is allowed to vote on this node (`Content#votable_by?`).
    #[must_use]
    pub fn is_votable_by(&self, account: &Account, already_voted: bool) -> bool {
        self.public
            && self.user_id != account.user_id
            && (account.nb_votes > 0 || account.is_amr())
            && !already_voted
    }

    /// Returns Redis key for a user's vote on this node (`nodes/{id}/votes/{account_id}`).
    #[must_use]
    pub fn vote_redis_key(node_id: i32, account_id: i32) -> String {
        format!("nodes/{node_id}/votes/{account_id}")
    }

    /// Returns Redis key for a user's last reading timestamp (`readings/{id}/{account_id}`).
    #[must_use]
    pub fn reading_redis_key(node_id: i32, account_id: i32) -> String {
        format!("readings/{node_id}/{account_id}")
    }

    /// Public listing query builder matching `Node.public_listing` / `Node.on_dashboard`.
    pub async fn public_listing_by_created_at(kinds: &[ContentKind], limit: u64, offset: u64) -> laravel::Result<Vec<Self>> {
        let types: Vec<String> = kinds.iter().map(|k| k.as_str().to_owned()).collect();
        if types.is_empty() {
            return Ok(Vec::new());
        }
        db::query!(
            "SELECT * FROM nodes WHERE public = 1 AND content_type IN ({...types}) ORDER BY created_at DESC LIMIT {limit} OFFSET {offset}"
        )
        .select_as::<Self>()
        .await
    }

    /// Returns popular public tags for this node ordered by tagging frequency (`Node#popular_tags`).
    pub async fn popular_tags(&self, limit: u64) -> laravel::Result<Vec<TagSummary>> {
        let node_id = self.id;
        db::query!(
            "SELECT tags.name AS name, COUNT(tags.id) AS cnt \
             FROM tags INNER JOIN taggings ON taggings.tag_id = tags.id \
             WHERE tags.public = 1 AND taggings.node_id = {node_id} \
             GROUP BY tags.id ORDER BY cnt DESC LIMIT {limit}"
        )
        .select_as::<TagSummary>()
        .await
    }
}

/// Comment lifecycle state (`comments.state`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum CommentState {
    #[default]
    Published,
    Deleted,
}

/// Lightweight footer comment projection (`Comment.footer`).
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct FooterComment {
    pub id: i32,
    pub node_id: i32,
    pub title: String,
}

/// Threaded user comment attached to a `Node` (`comments` table).
#[model(table = "comments")]
pub struct Comment {
    pub id: i32,
    pub node_id: i32,
    pub user_id: Option<i32>,
    #[default]
    pub state: CommentState,
    pub title: String,
    #[default]
    pub score: i32,
    #[default]
    pub answered_to_self: bool,
    pub materialized_path: Option<String>,
    pub body: Option<String>,
    pub wiki_body: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub node: BelongsTo<Node>,
    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
}

impl Comment {
    /// Each comment ID in `materialized_path` is zero-padded to 12 characters.
    pub const PATH_SIZE: usize = 12;
    /// Maximum tree depth allowed by `varchar(1022)` (`1022 / 12 = 85`).
    pub const MAX_DEPTH: usize = 1022 / Self::PATH_SIZE;
    /// Grace window in minutes during which an author can edit a leaf comment.
    pub const EDITION_PERIOD_IN_MINUTES: i64 = 5;
    pub const VOTE_TTL_SECONDS: u64 = 7_776_000; // 3 months
    pub const MAX_TITLE_LEN: usize = 160;

    /// Formats a single ID segment (`%012d`).
    #[must_use]
    pub fn format_path_segment(id: i32) -> String {
        format!("{id:0>width$}", width = Self::PATH_SIZE)
    }

    /// Builds the `materialized_path` for comment `id` given its optional parent's path.
    #[must_use]
    pub fn build_materialized_path(parent_path: Option<&str>, id: i32) -> String {
        let prefix = parent_path.unwrap_or_default();
        format!("{prefix}{}", Self::format_path_segment(id))
    }

    /// Extracts the direct parent comment ID from `materialized_path`, if any.
    #[must_use]
    pub fn parse_parent_id(materialized_path: &str) -> Option<i32> {
        let len = materialized_path.len();
        if len < Self::PATH_SIZE * 2 {
            return None;
        }
        let start = len - Self::PATH_SIZE * 2;
        let end = len - Self::PATH_SIZE;
        materialized_path[start..end].parse::<i32>().ok().filter(|&id| id > 0)
    }

    /// Zero-based depth in the comment thread (`(path.len() / 12) - 1`).
    #[must_use]
    pub fn depth(&self) -> usize {
        self.materialized_path
            .as_deref()
            .map_or(0, |path| (path.len() / Self::PATH_SIZE).saturating_sub(1))
    }

    /// Returns whether this comment is a root comment (`depth == 0`).
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.depth() == 0
    }

    /// Parses all ancestor comment IDs from `materialized_path` (excluding self).
    #[must_use]
    pub fn ancestor_ids(&self) -> Vec<i32> {
        let Some(path) = self.materialized_path.as_deref() else {
            return Vec::new();
        };
        let total_segments = path.len() / Self::PATH_SIZE;
        if total_segments <= 1 {
            return Vec::new();
        }
        (0..total_segments - 1)
            .filter_map(|idx| {
                let start = idx * Self::PATH_SIZE;
                path[start..start + Self::PATH_SIZE].parse::<i32>().ok()
            })
            .collect()
    }

    /// Returns the direct parent comment ID parsed from `materialized_path`.
    #[must_use]
    pub fn parent_id(&self) -> Option<i32> {
        self.materialized_path.as_deref().and_then(Self::parse_parent_id)
    }

    /// Default reply title (`"Re: ..."` unless already prefixed with `"Re:"`).
    #[must_use]
    pub fn reply_title(parent_title: &str) -> String {
        if parent_title.starts_with("Re:") {
            parent_title.to_owned()
        } else {
            format!("Re: {parent_title}")
        }
    }

    /// Computes initial score on creation from the author's karma (`Comment#default_score`).
    #[must_use]
    pub fn default_score(karma: i32, is_post: bool) -> i32 {
        if karma > 0 {
            let base = (karma as f64).log10().floor() as i32 - 1;
            if is_post { base.max(1) } else { base }
        } else {
            (-2 + karma / 30).max(-10)
        }
    }

    /// Score clamped to `[-10, 10]` for CSS display (`Comment#bound_score`).
    #[must_use]
    pub fn bound_score(&self) -> i32 {
        self.score.clamp(-10, 10)
    }

    /// Returns whether this comment is soft-deleted.
    #[must_use]
    pub const fn is_deleted(&self) -> bool {
        matches!(self.state, CommentState::Deleted)
    }

    /// Returns whether `viewer` can see this comment (`Comment#viewable_by?`).
    #[must_use]
    pub const fn viewable_by(&self, viewer: Option<&Account>) -> bool {
        !self.is_deleted() || matches!(viewer, Some(acc) if acc.is_admin())
    }

    /// Returns whether `account` can edit this comment (`Comment#updatable_by?`).
    #[must_use]
    pub fn updatable_by(&self, account: &Account, has_children: bool, now: Timestamp) -> bool {
        if account.is_amr() {
            return true;
        }
        let Some(created_at) = self.created_at else {
            return false;
        };
        self.user_id == account.user_id
            && !has_children
            && (now.as_second() - created_at.as_second()) <= Self::EDITION_PERIOD_IN_MINUTES * 60
    }

    /// Returns whether `account` can delete this comment (`Comment#destroyable_by?`).
    #[must_use]
    pub const fn destroyable_by(&self, account: &Account) -> bool {
        account.is_amr()
    }

    /// Returns whether `account` can vote on this comment (`Comment#votable_by?`).
    #[must_use]
    pub fn votable_by(&self, account: &Account, already_voted: bool, now: Timestamp) -> bool {
        if self.is_deleted() || self.user_id == account.user_id || already_voted {
            return false;
        }
        let within_window = self
            .created_at
            .is_some_and(|ts| now.as_second() - ts.as_second() < 90 * 86_400);
        within_window && (account.nb_votes > 0 || account.is_amr())
    }

    /// Returns whether the author has already posted an ancestor comment on the same node (`Comment#answer_to_self?`).
    pub async fn has_ancestor_by_same_user(&self) -> laravel::Result<bool> {
        if self.is_root() {
            return Ok(false);
        }
        let (Some(user_id), Some(path)) = (self.user_id, self.materialized_path.as_deref()) else {
            return Ok(false);
        };
        let node_id = self.node_id;
        let id = self.id;
        let cnt: Option<i64> = db::query!(
            "SELECT COUNT(*) FROM comments \
             WHERE node_id = {node_id} AND user_id = {user_id} \
             AND LOCATE(materialized_path, {path}) > 0 AND id != {id} LIMIT 1"
        )
        .scalar()
        .await?;
        Ok(cnt.unwrap_or(0) > 0)
    }

    /// Footer query with MariaDB index hint (`Comment.footer`).
    pub async fn footer() -> laravel::Result<Vec<FooterComment>> {
        db::query!(
            "SELECT comments.id, comments.node_id, comments.title \
             FROM comments USE INDEX (index_comments_on_state_and_created_at) \
             INNER JOIN nodes ON nodes.id = comments.node_id \
             WHERE comments.state = 'published' AND nodes.public = 1 \
             ORDER BY comments.created_at DESC LIMIT 12"
        )
        .select_as::<FooterComment>()
        .await
    }
}

/// Tree node built from `comments.materialized_path` (`app/models/threads.rb`).
#[derive(Clone, Debug, Serialize)]
pub struct CommentThread {
    pub comment: Comment,
    pub children: Vec<CommentThread>,
}

impl CommentThread {
    /// Builds a nested thread forest from comments sorted by ascending `materialized_path`.
    #[must_use]
    pub fn build_tree(comments: Vec<Comment>) -> Vec<Self> {
        let mut roots: Vec<Self> = Vec::new();
        // Stack of indices tracking the active root and child chain down to current depth.
        let mut path_indices: Vec<usize> = Vec::new();

        for comment in comments {
            let depth = comment.depth();
            let node = Self {
                comment,
                children: Vec::new(),
            };
            if depth == 0 || path_indices.is_empty() {
                path_indices.clear();
                path_indices.push(roots.len());
                roots.push(node);
            } else {
                while path_indices.len() > depth {
                    path_indices.pop();
                }
                let mut target = &mut roots[path_indices[0]];
                for &idx in &path_indices[1..] {
                    target = &mut target.children[idx];
                }
                path_indices.push(target.children.len());
                target.children.push(node);
            }
        }

        roots
    }

    /// Loads all threaded comments for `node_id` ordered by `materialized_path ASC`.
    pub async fn all_for_node(node_id: i32) -> laravel::Result<Vec<Self>> {
        let comments = Comment::query()
            .filter(Comment::node_id.eq(node_id) & !Comment::materialized_path.is_null())
            .order_by(Comment::materialized_path.asc())
            .with(Comment::user)
            .get()
            .await?;
        Ok(Self::build_tree(comments))
    }
}

/// Tag projection used in footer / near-tags queries.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct TagSummary {
    pub name: String,
    pub cnt: i64,
}

/// Public tag projection (`Tag.public_tags`).
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct PublicTagRow {
    pub name: String,
    pub taggings_count: i32,
}

/// Community tag applied to nodes (`tags` table).
#[model(table = "tags", route_key = "name")]
pub struct Tag {
    pub id: i32,
    pub name: String,
    #[default]
    pub taggings_count: i32,
    #[default]
    pub public: bool,

    #[has_many]
    pub taggings: HasMany<Tagging>,
    #[belongs_to_many(table = "taggings", foreign_join_key = "tag_id", related_join_key = "node_id")]
    pub nodes: BelongsToMany<Node>,
}

impl Tag {
    pub const MAX_NAME_LEN: usize = 64;

    /// Returns whether `account` can edit tag visibility (`Tag#updatable_by?`).
    #[must_use]
    pub const fn updatable_by(&self, account: &Account) -> bool {
        account.is_amr()
    }

    /// Autocomplete matching public tag names (`Tag.autocomplete`).
    pub async fn autocomplete(query: &str, limit: u64) -> laravel::Result<Vec<String>> {
        Self::query()
            .filter(Self::public.eq(true) & Self::name.contains(query))
            .order_by(Self::taggings_count.desc())
            .limit(limit)
            .pluck(Self::name)
            .await
    }

    /// Top 12 public tags used on visible nodes in the past month (`Tag.footer`).
    pub async fn footer() -> laravel::Result<Vec<String>> {
        let rows: Vec<(String,)> = db::query!(
            "SELECT tags.name \
             FROM tags \
             INNER JOIN taggings ON taggings.tag_id = tags.id \
             INNER JOIN nodes ON nodes.id = taggings.node_id \
             WHERE tags.public = 1 AND nodes.public = 1 \
             AND taggings.created_at > DATE_SUB(NOW(), INTERVAL 1 MONTH) \
             GROUP BY taggings.tag_id \
             ORDER BY COUNT(*) DESC LIMIT 12"
        )
        .select_as::<(String,)>()
        .await?;
        Ok(rows.into_iter().map(|(name,)| name).collect())
    }

    /// Related public tags co-occurring on the same nodes (`Tag#near_tags`).
    pub async fn near_tags(&self) -> laravel::Result<Vec<TagSummary>> {
        let tag_id = self.id;
        db::query!(
            "SELECT t.name AS name, COUNT(tg.id) AS cnt \
             FROM tags t JOIN taggings tg ON t.id = tg.tag_id \
             WHERE tg.node_id IN (SELECT DISTINCT node_id FROM taggings WHERE tag_id = {tag_id}) \
             AND t.id != {tag_id} AND t.public = 1 \
             GROUP BY tg.tag_id ORDER BY cnt DESC LIMIT 10"
        )
        .select_as::<TagSummary>()
        .await
    }

    /// Paginated public tags ordered by ascending `taggings_count` (`Tag.public_tags`).
    pub async fn public_tags(offset: u64, count: u64) -> laravel::Result<Vec<PublicTagRow>> {
        db::query!(
            "SELECT t.name, t.taggings_count FROM tags t \
             WHERE t.public = 1 ORDER BY t.taggings_count ASC LIMIT {offset}, {count}"
        )
        .select_as::<PublicTagRow>()
        .await
    }
}

/// Join entity linking a `Tag`, a `Node`, and the `User` who applied it (`taggings` table).
#[model(table = "taggings")]
pub struct Tagging {
    pub id: i32,
    pub tag_id: i32,
    pub node_id: i32,
    pub user_id: Option<i32>,
    pub created_at: Option<Timestamp>,

    #[belongs_to]
    pub tag: BelongsTo<Tag>,
    #[belongs_to]
    pub node: BelongsTo<Node>,
    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
}

static INVALID_TAG_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\p{Word}'+\-]").expect("valid taglist regex"));

/// Space-separated normalized tag list (`app/models/tag_list.rb`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagList(pub Vec<String>);

impl TagList {
    /// Parses a whitespace-delimited tag string, normalizing and deduplicating tokens.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let mut list = Self::default();
        list.add(input.split_whitespace());
        list
    }

    /// Appends raw tag names and cleans/deduplicates the list.
    pub fn add<'a>(&mut self, names: impl IntoIterator<Item = &'a str>) {
        for raw in names {
            let cleaned = INVALID_TAG_CHARS.replace_all(raw, "").to_lowercase();
            if !cleaned.is_empty() && !self.0.contains(&cleaned) {
                self.0.push(cleaned);
            }
        }
    }

    /// Returns the tags slice.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.0
    }
}

impl fmt::Display for TagList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join(" "))
    }
}

/// Historical FriendlyId slug redirects (`friendly_id_slugs` table).
#[model(table = "friendly_id_slugs")]
pub struct FriendlyIdSlug {
    pub id: i32,
    pub slug: Option<String>,
    pub sluggable_id: Option<i32>,
    pub sluggable_type: Option<MorphType<Sluggable>>,
    pub created_at: Option<Timestamp>,

    #[morph_to]
    pub sluggable: MorphTo<Option<Sluggable>>,
}
