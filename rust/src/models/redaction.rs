use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

use laravel::db;
use laravel::model::{BelongsTo, HasMany, HasManyThrough, MorphOne, model};
use laravel::time::Timestamp;
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::accounts::{Account, User};
use super::contents::{Comment, Node};

/// News workflow state (`news.state` in `app/models/news.rb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum NewsState {
    #[default]
    Draft,
    Candidate,
    Published,
    Refused,
    Deleted,
}

impl NewsState {
    /// Returns the database string representation of this state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Candidate => "candidate",
            Self::Published => "published",
            Self::Refused => "refused",
            Self::Deleted => "deleted",
        }
    }
}

/// Author/editor participation summary returned by `News#attendees`.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct NewsAttendee {
    pub id: i32,
    pub name: Option<String>,
    pub cached_slug: String,
    pub nb_editions: i64,
}

/// Collaborative news article ("Dépêche") (`news` table).
#[model(table = "news", morph = "News", route_key = "cached_slug")]
pub struct News {
    pub id: i32,
    #[default]
    pub state: NewsState,
    pub title: String,
    pub cached_slug: String,
    pub moderator_id: Option<i32>,
    pub section_id: i32,
    pub author_name: String,
    pub author_email: String,
    pub body: Option<String>,
    pub second_part: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub submitted_at: Option<Timestamp>,

    #[belongs_to]
    pub section: BelongsTo<Section>,
    #[belongs_to(foreign_key = "moderator_id")]
    pub moderator: BelongsTo<Option<User>>,
    #[has_many]
    pub links: HasMany<Link>,
    #[has_many]
    pub paragraphs: HasMany<Paragraph>,
    #[has_many]
    pub versions: HasMany<NewsVersion>,
    #[morph_one(Node::content)]
    pub node: MorphOne<Option<Node>>,
    #[has_many_through(News::node, Node::comments)]
    pub comments: HasManyThrough<Comment>,
}

impl News {
    pub const CONTENT_LABEL: &'static str = "Dépêche";
    pub const DEFAULT_FIRST_PART: &'static str = "Un **court chapeau** introduisant l’article, ou le synthétisant, aidera les lecteurs à savoir s’ils doivent lire la suite de votre article. Nous vous recommandons d'ajouter une illustration. (Vous pouvez éditer ce paragraphe en cliquant sur le crayon !)";
    pub const DEFAULT_SECOND_PART: &'static str = "Votre article commence ici. Un sommaire sera automatiquement créé si nécessaire. Pensez à l'orthographe et aux liens explicatifs vers Wikipedia. (Vous pouvez éditer ce paragraphe en cliquant sur le crayon !)";
    pub const DEFAULT_PARAGRAPH: &'static str = "Vous pouvez éditer ce paragraphe en cliquant sur le crayon !";
    pub const LINUXFR_BOT: &'static str = "Le bot LinuxFr";
    pub const MODERATION_TEAM: &'static str = "L'équipe de modération";
    pub const URGENT_REDIS_SET: &'static str = "news/urgent";
    pub const MAX_TITLE_LEN: usize = 160;
    pub const MAX_AUTHOR_NAME_LEN: usize = 32;
    pub const MAX_AUTHOR_EMAIL_LEN: usize = 64;

    /// Acceptance score threshold: `amr_count / 7` (`News.accept_threshold`).
    #[must_use]
    pub const fn accept_threshold(amr_count: i64) -> i64 {
        amr_count / 7
    }

    /// Refusal score threshold: `-amr_count / 6` (`News.refuse_threshold`).
    #[must_use]
    pub const fn refuse_threshold(amr_count: i64) -> i64 {
        -(amr_count / 6)
    }

    /// Whether a candidate news item has enough positive score to be accepted.
    #[must_use]
    pub const fn is_acceptable(score: i32, amr_count: i64) -> bool {
        (score as i64) > Self::accept_threshold(amr_count)
    }

    /// Whether a candidate news item has enough negative score to be refused/rewritten.
    #[must_use]
    pub const fn is_refusable(score: i32, amr_count: i64) -> bool {
        (score as i64) < Self::refuse_threshold(amr_count)
    }

    /// State-machine guard checks (`app/models/news.rb`).
    #[must_use]
    pub const fn can_submit(&self) -> bool {
        matches!(self.state, NewsState::Draft)
    }

    #[must_use]
    pub const fn can_accept(&self) -> bool {
        matches!(self.state, NewsState::Candidate)
    }

    #[must_use]
    pub const fn can_refuse(&self) -> bool {
        matches!(self.state, NewsState::Candidate)
    }

    #[must_use]
    pub const fn can_rewrite(&self) -> bool {
        matches!(self.state, NewsState::Candidate)
    }

    #[must_use]
    pub const fn can_delete(&self) -> bool {
        matches!(self.state, NewsState::Published)
    }

    #[must_use]
    pub const fn can_erase(&self) -> bool {
        matches!(self.state, NewsState::Draft)
    }

    #[must_use]
    pub const fn is_draft(&self) -> bool {
        matches!(self.state, NewsState::Draft)
    }

    #[must_use]
    pub const fn is_candidate(&self) -> bool {
        matches!(self.state, NewsState::Candidate)
    }

    #[must_use]
    pub const fn is_published(&self) -> bool {
        matches!(self.state, NewsState::Published)
    }

    /// ACL checks (`app/models/news.rb`).
    #[must_use]
    pub const fn viewable_by(&self, account: Option<&Account>) -> bool {
        if self.is_published() {
            return true;
        }
        match account {
            Some(acc) => self.is_draft() || acc.is_amr(),
            None => false,
        }
    }

    #[must_use]
    pub const fn updatable_by(&self, account: &Account) -> bool {
        if self.is_published() {
            account.is_amr()
        } else {
            self.viewable_by(Some(account))
        }
    }

    #[must_use]
    pub const fn destroyable_by(&self, account: &Account) -> bool {
        account.is_amr()
    }

    #[must_use]
    pub const fn followupable_by(&self, account: &Account) -> bool {
        self.is_draft() && (account.is_editor() || account.is_admin())
    }

    #[must_use]
    pub const fn reassignable_by(&self, account: &Account) -> bool {
        account.is_editor() || account.is_amr()
    }

    #[must_use]
    pub const fn pppable_by(&self, account: &Account) -> bool {
        self.is_published() && account.is_amr()
    }

    /// Redis lock key for reorganizing paragraphs (`locks/{id}/reorganize`).
    #[must_use]
    pub fn lock_key(&self) -> String {
        format!("locks/{}/reorganize", self.id)
    }

    /// Lists contributors who authored `news_versions` for this article (`News#attendees`).
    pub async fn attendees(&self) -> laravel::Result<Vec<NewsAttendee>> {
        let news_id = self.id;
        db::query!(
            "SELECT users.id, users.name, users.cached_slug, COUNT(news_versions.id) AS nb_editions \
             FROM users INNER JOIN news_versions ON news_versions.user_id = users.id \
             WHERE news_versions.news_id = {news_id} \
             GROUP BY users.id ORDER BY nb_editions DESC"
        )
        .select_as::<NewsAttendee>()
        .await
    }
}

/// Immutable revision snapshot of a `News` article (`news_versions` table).
#[model(table = "news_versions")]
pub struct NewsVersion {
    pub id: i32,
    pub news_id: i32,
    pub user_id: Option<i32>,
    pub version: Option<i32>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub second_part: Option<String>,
    pub links: Option<String>,
    pub created_at: Option<Timestamp>,

    #[belongs_to]
    pub news: BelongsTo<News>,
    #[belongs_to]
    pub user: BelongsTo<Option<User>>,
}

impl NewsVersion {
    /// Human-readable revision label (`NewsVersion#message`).
    #[must_use]
    pub fn message(&self) -> String {
        match self.version {
            Some(v) => format!("Révision nᵒ\u{00a0}{v}"),
            None => "Révision".to_owned(),
        }
    }
}

static FENCED_CODE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^``` ?(.+?)\r?\n([\s\S]+?)\r?\n```\s*\r?$").expect("valid code fence regex"));
static BLANK_LINE_SEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\r?\n\s{0,3}\r?\n").expect("valid paragraph split regex"));

/// Individual collaborative paragraph of a `News` article (`paragraphs` table).
#[model(table = "paragraphs")]
pub struct Paragraph {
    pub id: i32,
    pub news_id: i32,
    pub position: Option<i32>,
    pub second_part: Option<bool>,
    pub body: Option<String>,
    pub wiki_body: Option<String>,

    #[belongs_to]
    pub news: BelongsTo<News>,
}

impl Paragraph {
    pub const LOCK_TTL_SECONDS: u64 = 1200;

    /// Returns `"second_part"` or `"first_part"` (`Paragraph#part`).
    #[must_use]
    pub const fn part(&self) -> &'static str {
        if matches!(self.second_part, Some(true)) {
            "second_part"
        } else {
            "first_part"
        }
    }

    /// Redis lock key for editing this paragraph (`locks/{news_id}/p/{id}`).
    #[must_use]
    pub fn lock_key(&self) -> String {
        format!("locks/{}/p/{}", self.news_id, self.id)
    }

    /// Splits `wiki_body` on blank lines while preserving fenced code blocks (`Paragraph#split_body`).
    #[must_use]
    pub fn split_body(wiki_body: &str) -> Vec<String> {
        if wiki_body.trim().is_empty() {
            return Vec::new();
        }

        let mut codemap: HashMap<String, String> = HashMap::new();
        let mut idx = 0usize;
        let masked = FENCED_CODE_RE.replace_all(wiki_body, |caps: &regex::Captures<'_>| {
            let full = caps.get(0).map_or("", |m| m.as_str()).trim_end_matches(['\r', '\n']);
            let placeholder = format!("__CODE_BLOCK_{idx}__");
            idx += 1;
            codemap.insert(placeholder.clone(), full.to_owned());
            format!("{placeholder}\n")
        });

        let mut parts = Vec::new();
        let mut cursor = 0usize;
        for m in BLANK_LINE_SEP_RE.find_iter(&masked) {
            let left = &masked[cursor..m.start()];
            if !left.trim().is_empty() {
                let mut segment = format!("{}{}", left.trim_start_matches(['\r', '\n', ' ']), m.as_str());
                for (placeholder, code) in &codemap {
                    segment = segment.replace(placeholder, code);
                }
                parts.push(segment);
            }
            cursor = m.end();
        }
        let tail = &masked[cursor..];
        if !tail.trim().is_empty() {
            let mut segment = tail.trim_start_matches(['\r', '\n', ' ']).to_owned();
            for (placeholder, code) in &codemap {
                segment = segment.replace(placeholder, code);
            }
            parts.push(segment);
        }

        parts
    }
}

/// External reference link attached to a `News` article (`links` table).
#[model(table = "links")]
pub struct Link {
    pub id: i32,
    pub news_id: i32,
    pub title: String,
    pub url: String,
    pub lang: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[belongs_to]
    pub news: BelongsTo<News>,
}

impl Link {
    pub const LOCK_TTL_SECONDS: u64 = 300;
    pub const MAX_TITLE_LEN: usize = 100;
    pub const MAX_URL_LEN: usize = 2047;

    /// Redis key storing the target URL for `/redirect/:id` (`links/{id}/url`).
    #[must_use]
    pub fn url_redis_key(link_id: i32) -> String {
        format!("links/{link_id}/url")
    }

    /// Redis key storing the click counter (`links/{id}/hits`).
    #[must_use]
    pub fn hits_redis_key(link_id: i32) -> String {
        format!("links/{link_id}/hits")
    }

    /// Redis lock key for editing this link (`locks/{news_id}/l/{id}`).
    #[must_use]
    pub fn lock_key(&self) -> String {
        format!("locks/{}/l/{}", self.news_id, self.id)
    }
}

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}\u{00a0}: {}", self.lang, self.title, self.url)
    }
}

/// Section lifecycle state (`sections.state`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum SectionState {
    #[default]
    Published,
    Archived,
}

/// Topic section classifying `News` articles (`sections` table).
#[model(table = "sections", morph = "Section", route_key = "cached_slug")]
pub struct Section {
    pub id: i32,
    #[default]
    pub state: SectionState,
    pub title: String,
    pub cached_slug: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,

    #[has_many]
    pub news: HasMany<News>,
}

impl Section {
    pub const DEFAULT_TITLE: &'static str = "LinuxFr.org";
    pub const MAX_TITLE_LEN: usize = 32;

    /// Finds the default section (`title = 'LinuxFr.org'`).
    pub async fn default_section() -> laravel::Result<Option<Self>> {
        Self::query().filter(Self::title.eq(Self::DEFAULT_TITLE)).first().await
    }

    /// Returns all published sections sorted alphabetically (`Section.published`).
    pub async fn published() -> laravel::Result<Vec<Self>> {
        Self::query()
            .filter(Self::state.eq(SectionState::Published))
            .order_by(Self::title.asc())
            .get()
            .await
    }

    /// Section icon path (`Section#image`).
    #[must_use]
    pub fn image_path(&self) -> String {
        format!("/images/sections/{}.png", self.id)
    }
}
