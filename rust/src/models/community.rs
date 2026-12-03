use std::collections::HashMap;
use std::sync::LazyLock;

use laravel::model::{BelongsTo, HasMany, HasManyThrough, MorphOne, model};
use laravel::time::Timestamp;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::accounts::{Account, User};
use super::contents::{Comment, Node};
use super::redaction::News;

/// Personal user diary ("Journal") (`diaries` table).
#[model(table = "diaries", morph = "Diary", route_key = "cached_slug")]
pub struct Diary {
    pub id: i32,
    pub title: String,
    pub cached_slug: String,
    pub owner_id: Option<i32>,
    pub body: Option<String>,
    pub wiki_body: Option<String>,
    pub truncated_body: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub converted_news_id: Option<i32>,

    #[belongs_to(foreign_key = "owner_id")]
    pub owner: BelongsTo<Option<User>>,
    #[belongs_to(foreign_key = "converted_news_id")]
    pub converted_news: BelongsTo<Option<News>>,
    #[morph_one(Node::content)]
    pub node: MorphOne<Option<Node>>,
    #[has_many_through(Diary::node, Node::comments)]
    pub comments: HasManyThrough<Comment>,
}

impl Diary {
    pub const CONTENT_LABEL: &'static str = "Journal";
    pub const MAX_TITLE_LEN: usize = 160;

    /// Returns whether `account` can create a diary (`account.karma > 0`).
    #[must_use]
    pub const fn creatable_by(account: &Account) -> bool {
        account.karma > 0
    }

    /// Returns whether `account` can update or delete this diary (`Diary#updatable_by?`).
    #[must_use]
    pub const fn updatable_by(&self, account: &Account) -> bool {
        account.is_amr()
    }
}

/// Forum lifecycle state (`forums.state`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum ForumState {
    #[default]
    Active,
    Archived,
}

/// Discussion forum category (`forums` table).
#[model(table = "forums", morph = "Forum", route_key = "cached_slug")]
pub struct Forum {
    pub id: i32,
    #[default]
    pub state: ForumState,
    pub title: String,
    pub cached_slug: String,
    pub position: Option<i32>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[has_many]
    pub posts: HasMany<Post>,
}

impl Forum {
    pub const INTEREST_COEFFICIENT: i64 = 1;
    pub const MAX_TITLE_LEN: usize = 32;

    /// Returns active forums ordered by position (`Forum.active.sorted`).
    pub async fn active_sorted() -> laravel::Result<Vec<Self>> {
        Self::query()
            .filter(Self::state.eq(ForumState::Active))
            .order_by(Self::position.asc())
            .get()
            .await
    }

    /// Top-level forum group before `.` (`Forum#first_level`).
    #[must_use]
    pub fn first_level(&self) -> &str {
        self.title.split('.').next().unwrap_or(&self.title)
    }

    /// Sub-level forum name after `.` (`Forum#second_level`).
    #[must_use]
    pub fn second_level(&self) -> Option<&str> {
        self.title.split('.').nth(1)
    }
}

/// Forum question/thread ("Forum") (`posts` table).
#[model(table = "posts", morph = "Post", route_key = "cached_slug")]
pub struct Post {
    pub id: i32,
    pub forum_id: i32,
    pub title: String,
    pub cached_slug: String,
    pub body: Option<String>,
    pub wiki_body: Option<String>,
    pub truncated_body: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub forum: BelongsTo<Forum>,
    #[morph_one(Node::content)]
    pub node: MorphOne<Option<Node>>,
    #[has_many_through(Post::node, Node::comments)]
    pub comments: HasManyThrough<Comment>,
}

impl Post {
    pub const CONTENT_LABEL: &'static str = "Forum";
    pub const MAX_TITLE_LEN: usize = 160;

    /// Returns whether `account` can update this forum post (`Post#updatable_by?`).
    #[must_use]
    pub fn updatable_by(&self, account: &Account, node_user_id: Option<i32>) -> bool {
        (account.user_id.is_some() && node_user_id == account.user_id) || account.is_amr()
    }

    /// Returns whether `account` can delete this forum post (`Post#destroyable_by?`).
    #[must_use]
    pub const fn destroyable_by(&self, account: &Account) -> bool {
        account.is_amr()
    }
}

/// Poll workflow state (`polls.state` in `app/models/poll.rb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum PollState {
    #[default]
    Draft,
    Published,
    Refused,
    Archived,
    Deleted,
}

/// Community poll ("Sondage") (`polls` table).
#[model(table = "polls", morph = "Poll", route_key = "cached_slug")]
pub struct Poll {
    pub id: i32,
    #[default]
    pub state: PollState,
    pub title: String,
    pub cached_slug: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub wiki_explanations: Option<String>,
    pub explanations: Option<String>,

    #[has_many]
    pub answers: HasMany<PollAnswer>,
    #[morph_one(Node::content)]
    pub node: MorphOne<Option<Node>>,
    #[has_many_through(Poll::node, Node::comments)]
    pub comments: HasManyThrough<Comment>,
}

impl Poll {
    pub const CONTENT_LABEL: &'static str = "Sondage";
    pub const INTEREST_COEFFICIENT: i64 = 12;
    pub const VOTE_TTL_SECONDS: u64 = 86_400;
    pub const MAX_TITLE_LEN: usize = 128;

    /// Returns the currently published poll (`Poll.current`).
    pub async fn current() -> laravel::Result<Option<Self>> {
        Self::query()
            .filter(Self::state.eq(PollState::Published))
            .first()
            .await
    }

    /// Redis key tracking whether `ip` has voted in this poll (`polls/{id}/{ip}`).
    #[must_use]
    pub fn voter_ip_redis_key(&self, ip: &str) -> String {
        format!("polls/{}/{ip}", self.id)
    }

    /// Returns whether `viewer` can view this poll (`Poll#viewable_by?`).
    #[must_use]
    pub const fn viewable_by(&self, viewer: Option<&Account>) -> bool {
        if matches!(self.state, PollState::Published | PollState::Archived) {
            return true;
        }
        matches!(viewer, Some(acc) if acc.is_amr())
    }

    /// Sums votes across all `answers` (`Poll#total_votes`).
    pub async fn total_votes(&self) -> laravel::Result<i64> {
        let sum: Option<i64> = self.answers().sum(PollAnswer::votes).await?;
        Ok(sum.unwrap_or(0))
    }
}

/// Single choice option for a `Poll` (`poll_answers` table).
#[model(table = "poll_answers")]
pub struct PollAnswer {
    pub id: i32,
    pub poll_id: i32,
    pub answer: String,
    #[default]
    pub votes: i32,
    pub position: Option<i32>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub poll: BelongsTo<Poll>,
}

impl PollAnswer {
    pub const MAX_ANSWER_LEN: usize = 128;

    /// Percentage of votes (`0.0` when `total_votes == 0`).
    #[must_use]
    pub fn percent(&self, total_votes: i64) -> f64 {
        if total_votes <= 0 {
            0.0
        } else {
            100.0 * f64::from(self.votes) / (total_votes as f64)
        }
    }

    /// Formatted percentage string with one decimal (`"%.1f"`).
    #[must_use]
    pub fn percent_formatted(&self, total_votes: i64) -> String {
        format!("{:.1}", self.percent(total_votes))
    }
}

/// Tracker ticket state (`trackers.state` in `app/models/tracker.rb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum TrackerState {
    #[default]
    Opened,
    Fixed,
    Invalid,
}

impl TrackerState {
    /// Capitalized French state label (`Tracker::States`).
    #[must_use]
    pub const fn label_fr(self) -> &'static str {
        match self {
            Self::Opened => "Ouverte",
            Self::Fixed => "Corrigée",
            Self::Invalid => "Invalide",
        }
    }

    /// Lowercase French state label (`Tracker#state_name`).
    #[must_use]
    pub const fn state_name(self) -> &'static str {
        match self {
            Self::Opened => "ouverte",
            Self::Fixed => "corrigée",
            Self::Invalid => "invalide",
        }
    }
}

/// Bug report / feature request ("Suivi") (`trackers` table).
#[model(table = "trackers", morph = "Tracker", route_key = "cached_slug")]
pub struct Tracker {
    pub id: i32,
    #[default]
    pub state: TrackerState,
    pub title: String,
    pub cached_slug: String,
    pub category_id: i32,
    pub assigned_to_user_id: Option<i32>,
    pub body: Option<String>,
    pub wiki_body: Option<String>,
    pub truncated_body: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub category: BelongsTo<Category>,
    #[belongs_to(foreign_key = "assigned_to_user_id")]
    pub assigned_to_user: BelongsTo<Option<User>>,
    #[morph_one(Node::content)]
    pub node: MorphOne<Option<Node>>,
    #[has_many_through(Tracker::node, Node::comments)]
    pub comments: HasManyThrough<Comment>,
}

impl Tracker {
    pub const CONTENT_LABEL: &'static str = "Suivi";
    pub const RESERVED_WORDS: &'static [&'static str] = &["index", "nouveau", "modifier", "comments"];
    pub const MAX_TITLE_LEN: usize = 100;

    /// Returns whether `account` can update this tracker (`Tracker#updatable_by?`).
    #[must_use]
    pub fn updatable_by(&self, account: &Account, node_user_id: Option<i32>) -> bool {
        account.is_maintainer()
            || account.is_amr()
            || (account.user_id.is_some() && account.user_id == node_user_id)
    }

    /// Returns whether `account` can delete this tracker (`Tracker#destroyable_by?`).
    #[must_use]
    pub const fn destroyable_by(&self, account: &Account) -> bool {
        account.is_maintainer() || account.is_amr()
    }
}

/// Tracker category (`categories` table).
#[model(table = "categories")]
pub struct Category {
    pub id: i32,
    pub title: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[has_many]
    pub trackers: HasMany<Tracker>,
}

impl Category {
    pub const MAX_TITLE_LEN: usize = 32;

    /// Returns all categories ordered alphabetically by `title`.
    pub async fn ordered() -> laravel::Result<Vec<Self>> {
        Self::query().order_by(Self::title.asc()).get().await
    }
}

/// Collaborative wiki page ("Page wiki") (`wiki_pages` table).
#[model(table = "wiki_pages", morph = "WikiPage", route_key = "cached_slug")]
pub struct WikiPage {
    pub id: i32,
    pub title: String,
    pub cached_slug: String,
    pub body: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub truncated_body: Option<String>,

    #[has_many]
    pub versions: HasMany<WikiVersion>,
    #[morph_one(Node::content)]
    pub node: MorphOne<Option<Node>>,
    #[has_many_through(WikiPage::node, Node::comments)]
    pub comments: HasManyThrough<Comment>,
}

impl WikiPage {
    pub const CONTENT_LABEL: &'static str = "Page wiki";
    pub const HOME_PAGE: &'static str = "LinuxFr.org";
    pub const INTEREST_COEFFICIENT: i64 = 4;
    pub const RESERVED_WORDS: &'static [&'static str] = &["index", "nouveau", "modifications", "pages"];
    pub const MAX_TITLE_LEN: usize = 100;

    /// Returns whether `title` collides with a reserved wiki route name (case-insensitive).
    #[must_use]
    pub fn is_reserved_title(title: &str) -> bool {
        let lower = title.to_lowercase();
        Self::RESERVED_WORDS.contains(&lower.as_str())
    }

    /// Returns whether this page is the wiki home page (`WikiPage#home_page?`).
    #[must_use]
    pub fn is_home_page(&self) -> bool {
        self.title == Self::HOME_PAGE
    }

    /// Finds the wiki home page (`WikiPage.home_page`).
    pub async fn home_page() -> laravel::Result<Option<Self>> {
        Self::query().filter(Self::title.eq(Self::HOME_PAGE)).first().await
    }

    /// Returns whether `account` can create or edit wiki pages (`karma > DEFAULT_KARMA`).
    #[must_use]
    pub const fn editable_by(account: &Account) -> bool {
        account.karma > Account::DEFAULT_KARMA
    }

    /// Returns whether `account` can destroy wiki pages (`account.amr?`).
    #[must_use]
    pub const fn destroyable_by(&self, account: &Account) -> bool {
        account.is_amr()
    }
}

/// Immutable revision snapshot of a `WikiPage` (`wiki_versions` table).
#[model(table = "wiki_versions")]
pub struct WikiVersion {
    pub id: i32,
    pub wiki_page_id: i32,
    pub user_id: Option<i32>,
    pub version: Option<i32>,
    pub message: Option<String>,
    pub body: Option<String>,
    pub created_at: Option<Timestamp>,

    #[belongs_to]
    pub wiki_page: BelongsTo<WikiPage>,
    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
}

impl WikiVersion {
    pub const MAX_MESSAGE_LEN: usize = 255;

    /// Display revision message (`WikiVersion#message`).
    #[must_use]
    pub fn display_message(&self) -> String {
        match self.message.as_deref().filter(|m| !m.is_empty()) {
            Some(msg) => msg.to_owned(),
            None => format!("Révision nᵒ\u{00a0}{}", self.id),
        }
    }
}

/// External link bookmark shared by users ("Lien") (`bookmarks` table).
#[model(table = "bookmarks", morph = "Bookmark", route_key = "cached_slug")]
pub struct Bookmark {
    pub id: i32,
    pub title: String,
    pub cached_slug: String,
    pub owner_id: Option<i32>,
    pub link: String,
    pub lang: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to(foreign_key = "owner_id")]
    pub owner: BelongsTo<Option<User>>,
    #[morph_one(Node::content)]
    pub node: MorphOne<Option<Node>>,
    #[has_many_through(Bookmark::node, Node::comments)]
    pub comments: HasManyThrough<Comment>,
}

impl Bookmark {
    pub const CONTENT_LABEL: &'static str = "Lien";
    pub const LABEL_FOR_EXPAND: &'static str = "Discuter";
    pub const MAX_TITLE_LEN: usize = 160;
    pub const MAX_LINK_LEN: usize = 2047;

    /// Returns whether `account` can create a bookmark (`account.karma > 0`).
    #[must_use]
    pub const fn creatable_by(account: &Account) -> bool {
        account.karma > 0
    }

    /// Returns whether `account` can update or delete this bookmark.
    #[must_use]
    pub const fn updatable_by(&self, account: &Account) -> bool {
        account.is_amr()
    }
}

/// Tribune channel types (`Board::TYPES` in `app/models/board.rb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BoardType {
    #[default]
    Free,
    Writing,
    Amr,
    News,
}

impl BoardType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Writing => "Writing",
            Self::Amr => "AMR",
            Self::News => "News",
        }
    }

    #[must_use]
    pub fn from_str_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "free" => Some(Self::Free),
            "writing" => Some(Self::Writing),
            "amr" => Some(Self::Amr),
            "news" => Some(Self::News),
            _ => None,
        }
    }
}

static CONTROL_CHAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\x00-\x1f\x7f]").expect("valid control char regex"));

/// Redis-backed tribune message (`app/models/board.rb`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BoardMessage {
    pub id: Option<i64>,
    pub user_name: String,
    pub user_url: Option<String>,
    pub user_agent: String,
    pub object_type: BoardType,
    pub object_id: Option<i32>,
    pub message: String,
    pub created_at: i64,
}

impl BoardMessage {
    pub const NB_MSG_PER_CHAN: usize = 100;
    pub const ALLOWED_TAGS: &'static [&'static str] = &["b", "i", "u", "s", "strong", "em", "code"];
    pub const ID_COUNTER_KEY: &'static str = "boards/id";

    /// Redis list key for a tribune channel (`Board.chan_key`).
    #[must_use]
    pub fn chan_key(object_type: BoardType, object_id: Option<i32>) -> String {
        let lower = object_type.as_str().to_ascii_lowercase();
        match object_id {
            Some(id) => format!("boards/chans/{lower}/{id}"),
            None => format!("boards/chans/{lower}"),
        }
    }

    /// Redis hash key for a stored message (`boards/msg/{id}`).
    #[must_use]
    pub fn msg_key(id: i64) -> String {
        format!("boards/msg/{id}")
    }

    /// Parses a message from Redis hash fields (`Board#load`).
    #[must_use]
    pub fn from_redis_hash(
        id: i64,
        object_type: BoardType,
        object_id: Option<i32>,
        values: &HashMap<String, String>,
    ) -> Self {
        Self {
            id: Some(id),
            user_name: values.get("user").cloned().unwrap_or_default(),
            user_url: values.get("url").filter(|u| !u.is_empty()).cloned(),
            user_agent: values.get("ua").cloned().unwrap_or_default(),
            object_type,
            object_id,
            message: values.get("msg").cloned().unwrap_or_default(),
            created_at: values
                .get("date")
                .and_then(|d| d.parse::<i64>().ok())
                .unwrap_or(0),
        }
    }

    /// Strips ASCII control characters (`Board#remove_control_chars`).
    #[must_use]
    pub fn remove_control_chars(input: &str) -> String {
        CONTROL_CHAR_RE.replace_all(input, "").into_owned()
    }

    /// Checks whether `account` may read messages on this board (`Board#viewable_by?`).
    #[must_use]
    pub fn viewable_by(
        object_type: BoardType,
        account: Option<&Account>,
        news: Option<&News>,
        plonked: bool,
    ) -> bool {
        let Some(acc) = account else {
            return false;
        };
        match object_type {
            BoardType::News => news.is_some_and(|n| n.updatable_by(acc)),
            BoardType::Amr => acc.is_amr(),
            BoardType::Writing => acc.can_post_on_board(plonked),
            BoardType::Free => true,
        }
    }

    /// Checks whether `account` may post on this board (`Board#creatable_by?`).
    #[must_use]
    pub fn creatable_by(
        object_type: BoardType,
        account: Option<&Account>,
        news: Option<&News>,
        plonked: bool,
    ) -> bool {
        let Some(acc) = account else {
            return false;
        };
        acc.can_post_on_board(plonked) && Self::viewable_by(object_type, Some(acc), news, plonked)
    }
}

/// Real-time Redis pub/sub channel helpers (`app/models/push.rb`).
pub struct PushChannel;

impl PushChannel {
    pub const ID_COUNTER_KEY: &'static str = "push/id";

    /// Builds the Redis pub/sub channel pattern `b/{private_key}/{next_id}`.
    #[must_use]
    pub fn channel_name(private_key: &str, next_id: i64) -> String {
        format!("b/{private_key}/{next_id}")
    }

    /// Raw string input hashed by `Push.private_key`: `"{class_name}/{id}/{secret}"`.
    #[must_use]
    pub fn private_key_seed(class_name: &str, id: &str, secret: &str) -> String {
        format!("{class_name}/{id}/{secret}")
    }
}
