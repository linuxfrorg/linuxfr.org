use std::collections::BTreeMap;

use laravel::db;
use laravel::numeric::Decimal;
use laravel::time::Timestamp;
use serde::Serialize;

use super::accounts::AccountPreferences;
use super::contents::ContentKind;

/// Generic `(content_type, cnt)` row returned by group-by queries.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct ContentTypeCount {
    pub content_type: String,
    pub cnt: i64,
}

/// Generic `(year, content_type, cnt)` row.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct YearContentTypeCount {
    pub year: i32,
    pub content_type: String,
    pub cnt: i64,
}

/// Generic `(year, cnt)` row.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct YearCount {
    pub year: i32,
    pub cnt: i64,
}

/// Generic `(month, content_type, cnt)` row.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct MonthContentTypeCount {
    pub month: String,
    pub content_type: String,
    pub cnt: i64,
}

/// Generic `(day_name, weekday_idx, cnt)` row.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct WeekdayCount {
    pub d: String,
    pub day: i32,
    pub cnt: i64,
}

/// Generic `(name, cached_slug, cnt)` user leaderboard row.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct UserCountRow {
    pub name: Option<String>,
    pub cached_slug: String,
    pub cnt: i64,
}

/// Generic `(label, cnt)` row.
#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct LabelCountRow {
    pub label: String,
    pub cnt: i64,
}

// =============================================================================
// Statistics::Anonymous (`app/models/statistics/anonymous.rb`)
// =============================================================================

pub struct AnonymousStats;

impl AnonymousStats {
    pub async fn contents_per_type() -> laravel::Result<Vec<ContentTypeCount>> {
        db::query!(
            "SELECT content_type, COUNT(*) AS cnt \
             FROM nodes, users \
             WHERE public = 1 AND cached_slug = 'anonyme' AND nodes.user_id = users.id \
             GROUP BY content_type"
        )
        .select_as::<ContentTypeCount>()
        .await
    }

    pub async fn contents_per_year() -> laravel::Result<Vec<YearContentTypeCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(nodes.created_at, 'UTC', 'Europe/Paris')) AS year, content_type, COUNT(*) AS cnt \
             FROM nodes, users \
             WHERE public = 1 AND cached_slug = 'anonyme' AND nodes.user_id = users.id \
             GROUP BY year, content_type ORDER BY year, content_type"
        )
        .select_as::<YearContentTypeCount>()
        .await
    }

    pub async fn comments_per_type() -> laravel::Result<Vec<ContentTypeCount>> {
        db::query!(
            "SELECT content_type, COUNT(*) AS cnt \
             FROM comments, nodes, users \
             WHERE comments.node_id = nodes.id AND users.cached_slug = 'anonyme' \
             AND comments.state = 'published' AND comments.user_id = users.id \
             GROUP BY content_type"
        )
        .select_as::<ContentTypeCount>()
        .await
    }

    pub async fn taggings_per_type() -> laravel::Result<Vec<ContentTypeCount>> {
        db::query!(
            "SELECT content_type, COUNT(*) AS cnt \
             FROM taggings, nodes, users \
             WHERE taggings.node_id = nodes.id AND users.cached_slug = 'anonyme' \
             AND taggings.user_id = users.id \
             GROUP BY content_type"
        )
        .select_as::<ContentTypeCount>()
        .await
    }

    pub async fn taggings_per_year() -> laravel::Result<Vec<YearContentTypeCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(taggings.created_at, 'UTC', 'Europe/Paris')) AS year, content_type, COUNT(*) AS cnt \
             FROM taggings, nodes, users, tags \
             WHERE taggings.node_id = nodes.id AND users.cached_slug = 'anonyme' \
             AND taggings.user_id = users.id AND taggings.tag_id = tags.id AND tags.public = 1 \
             GROUP BY year, content_type ORDER BY year, content_type"
        )
        .select_as::<YearContentTypeCount>()
        .await
    }
}

// =============================================================================
// Statistics::Collective (`app/models/statistics/collective.rb`)
// =============================================================================

pub struct CollectiveStats;

impl CollectiveStats {
    pub async fn contents_per_type() -> laravel::Result<Vec<ContentTypeCount>> {
        db::query!(
            "SELECT content_type, COUNT(*) AS cnt \
             FROM nodes, users \
             WHERE public = 1 AND cached_slug = 'collectif' AND nodes.user_id = users.id \
             GROUP BY content_type"
        )
        .select_as::<ContentTypeCount>()
        .await
    }

    pub async fn contents_per_year() -> laravel::Result<Vec<YearContentTypeCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(nodes.created_at, 'UTC', 'Europe/Paris')) AS year, content_type, COUNT(*) AS cnt \
             FROM nodes, users \
             WHERE public = 1 AND cached_slug = 'collectif' AND nodes.user_id = users.id \
             GROUP BY year, content_type ORDER BY year, content_type"
        )
        .select_as::<YearContentTypeCount>()
        .await
    }
}

// =============================================================================
// Statistics::Applications (`app/models/statistics/applications.rb`)
// =============================================================================

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct TokenStateCount {
    pub expired_revoked: String,
    pub cnt: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct TokenYearExpiredCount {
    pub year: i32,
    pub expired: i64,
    pub cnt: i64,
}

pub struct ApplicationsStats;

impl ApplicationsStats {
    pub async fn applications_count() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM oauth_applications")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn applications_distinct_owners() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(DISTINCT(owner_id)) AS cnt FROM oauth_applications")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn access_grants_count() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM oauth_access_grants")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn access_grants_distinct_applications() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(DISTINCT(application_id)) AS cnt FROM oauth_access_grants")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn access_tokens_by_state() -> laravel::Result<Vec<TokenStateCount>> {
        db::query!(
            "SELECT COUNT(*) AS cnt, \
             CONCAT((DATE_ADD(created_at, INTERVAL expires_in SECOND) < NOW()), \
                    (IFNULL(revoked_at, DATE_ADD(NOW(), INTERVAL 1 YEAR)) < NOW())) AS expired_revoked \
             FROM oauth_access_tokens GROUP BY expired_revoked"
        )
        .select_as::<TokenStateCount>()
        .await
    }

    pub async fn access_tokens_distinct_applications() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(DISTINCT(application_id)) AS cnt FROM oauth_access_tokens")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn applications_by_year() -> laravel::Result<Vec<YearCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(oauth_applications.created_at, 'UTC', 'Europe/Paris')) AS year, COUNT(*) AS cnt \
             FROM oauth_applications GROUP BY year ORDER BY year"
        )
        .select_as::<YearCount>()
        .await
    }

    pub async fn access_grants_by_year() -> laravel::Result<Vec<YearCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(oauth_access_grants.created_at, 'UTC', 'Europe/Paris')) AS year, COUNT(*) AS cnt \
             FROM oauth_access_grants GROUP BY year ORDER BY year"
        )
        .select_as::<YearCount>()
        .await
    }

    pub async fn access_tokens_by_year() -> laravel::Result<Vec<TokenYearExpiredCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(oauth_access_tokens.created_at, 'UTC', 'Europe/Paris')) AS year, \
             (IFNULL(revoked_at, DATE_ADD(NOW(), INTERVAL 1 YEAR)) < NOW()) AS expired, \
             COUNT(*) AS cnt \
             FROM oauth_access_tokens GROUP BY year, expired ORDER BY year, expired"
        )
        .select_as::<TokenYearExpiredCount>()
        .await
    }
}

// =============================================================================
// Statistics::Comments (`app/models/statistics/comments.rb`)
// =============================================================================

pub struct CommentsStats;

impl CommentsStats {
    pub const REDIS_YEAR_PREFIX: &'static str = "stats/comments/year/";
    pub const REDIS_MONTH_PREFIX: &'static str = "stats/comments/month/";
    pub const REDIS_WDAY_PREFIX: &'static str = "stats/comments/wday/";

    pub async fn comments_by_content_type() -> laravel::Result<Vec<ContentTypeCount>> {
        db::query!(
            "SELECT content_type, COUNT(*) AS cnt \
             FROM comments, nodes \
             WHERE comments.node_id = nodes.id AND nodes.public = 1 \
             GROUP BY content_type"
        )
        .select_as::<ContentTypeCount>()
        .await
    }
}

// =============================================================================
// Statistics::Contents (`app/models/statistics/contents.rb`)
// =============================================================================

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct NewsStateCount {
    pub state: String,
    pub cnt: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct YearSizeRow {
    pub year: i32,
    pub cnt: Option<Decimal>,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct LicenseYearRow {
    pub year: i32,
    pub content_type: String,
    pub pct: Option<Decimal>,
}

pub struct ContentsStats;

impl ContentsStats {
    pub async fn contents() -> laravel::Result<Vec<ContentTypeCount>> {
        db::query!("SELECT content_type, COUNT(*) AS cnt FROM nodes WHERE public = 1 GROUP BY content_type")
            .select_as::<ContentTypeCount>()
            .await
    }

    pub async fn news_by_state() -> laravel::Result<BTreeMap<String, i64>> {
        let mut map = BTreeMap::from([
            ("candidate".to_owned(), 0),
            ("draft".to_owned(), 0),
            ("published".to_owned(), 0),
            ("refused".to_owned(), 0),
        ]);
        let rows = db::query!("SELECT state, COUNT(*) AS cnt FROM news GROUP BY state")
            .select_as::<NewsStateCount>()
            .await?;
        for row in rows {
            map.insert(row.state, row.cnt);
        }
        Ok(map)
    }

    pub async fn nb_news_authors() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(DISTINCT(author_name)) AS cnt FROM news WHERE state = 'published'")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn nb_news_accounts() -> laravel::Result<i64> {
        Ok(db::query!(
            "SELECT COUNT(DISTINCT(user_id)) AS cnt FROM nodes, news \
             WHERE nodes.content_id = news.id AND content_type = 'News' AND news.state = 'published'"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }

    pub async fn contents_by_year() -> laravel::Result<Vec<YearContentTypeCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS year, content_type, COUNT(*) AS cnt \
             FROM nodes WHERE public = 1 GROUP BY year, content_type ORDER BY year, content_type"
        )
        .select_as::<YearContentTypeCount>()
        .await
    }

    pub async fn contents_by_month() -> laravel::Result<Vec<MonthContentTypeCount>> {
        db::query!(
            "SELECT DATE_FORMAT(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris'), '%Y%m') AS month, \
             content_type, COUNT(*) AS cnt \
             FROM nodes \
             WHERE created_at > DATE_SUB(DATE_SUB(CURDATE(), INTERVAL 1 YEAR), INTERVAL DAY(CURDATE()) - 1 DAY) \
             AND public = 1 \
             GROUP BY month, content_type ORDER BY month ASC, content_type"
        )
        .select_as::<MonthContentTypeCount>()
        .await
    }

    pub async fn contents_by_day() -> laravel::Result<Vec<WeekdayCount>> {
        db::query!(
            "SELECT DAYNAME(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS d, \
             WEEKDAY(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS day, \
             COUNT(*) AS cnt \
             FROM nodes WHERE public = 1 GROUP BY d, day ORDER BY day ASC"
        )
        .select_as::<WeekdayCount>()
        .await
    }

    pub async fn news_size() -> laravel::Result<Vec<YearSizeRow>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS year, \
             ROUND(AVG(LENGTH(body) + LENGTH(second_part))) AS cnt \
             FROM news WHERE state = 'published' GROUP BY year ORDER BY year"
        )
        .select_as::<YearSizeRow>()
        .await
    }

    pub async fn contents_by_license() -> laravel::Result<Vec<LicenseYearRow>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS year, content_type, \
             ROUND(AVG(100 * cc_licensed)) AS pct \
             FROM nodes \
             WHERE (content_type = 'News' OR content_type = 'Diary') AND public = 1 \
             GROUP BY year, content_type HAVING (year >= 2010 AND pct > 0) ORDER BY year, content_type"
        )
        .select_as::<LicenseYearRow>()
        .await
    }
}

// =============================================================================
// Statistics::Moderation (`app/models/statistics/moderation.rb`)
// =============================================================================

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct ModerationByDayRow {
    pub content_type: String,
    pub d: String,
    pub day: i32,
    pub cnt: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct ModerationAverageTimeRow {
    pub year: i32,
    pub cnt: i64,
    pub duration: Option<i64>,
    pub std: Option<f64>,
    pub min: Option<i64>,
    pub max: Option<i64>,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct TopAmrRow {
    pub name: Option<String>,
    pub cached_slug: String,
    pub login: Option<String>,
    pub moderator_id: i32,
    pub cnt: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct LastNewsAtRow {
    pub last: Option<laravel::time::civil::Date>,
    pub days: Option<i64>,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct NewsByWeekRow {
    pub cnt: i64,
    pub weeks: i32,
}

pub struct ModerationStats;

impl ModerationStats {
    pub const ACTS_OF_MODERATION: &'static [&'static str] = &[
        "Interdiction de tribune",
        "a donné 50 points de karma",
        "Interdiction de poster des commentaires",
    ];

    pub async fn by_day() -> laravel::Result<Vec<ModerationByDayRow>> {
        db::query!(
            "SELECT content_type, \
             DAYNAME(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS d, \
             WEEKDAY(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS day, \
             COUNT(*) AS cnt \
             FROM nodes \
             WHERE (content_type = 'News' OR content_type = 'Poll') AND public = 1 \
             GROUP BY content_type, d, day ORDER BY content_type ASC, day ASC"
        )
        .select_as::<ModerationByDayRow>()
        .await
    }

    pub async fn acts_by_year_and_log(log_fragment: &str) -> laravel::Result<Vec<YearCount>> {
        let pattern = format!("%{log_fragment}%");
        db::query!(
            "SELECT YEAR(CONVERT_TZ(created_at, 'UTC', 'Europe/Paris')) AS year, COUNT(*) AS cnt \
             FROM logs WHERE description LIKE {pattern} GROUP BY year ORDER BY year"
        )
        .select_as::<YearCount>()
        .await
    }

    pub async fn nb_acts_since(user_id: i32, since: Option<Timestamp>) -> laravel::Result<i64> {
        let p0 = format!("%{}%", Self::ACTS_OF_MODERATION[0]);
        let p1 = format!("%{}%", Self::ACTS_OF_MODERATION[1]);
        let p2 = format!("%{}%", Self::ACTS_OF_MODERATION[2]);
        let cnt = match since {
            Some(ts) => {
                db::query!(
                    "SELECT COUNT(*) AS cnt FROM logs \
                     WHERE (description LIKE {p0} OR description LIKE {p1} OR description LIKE {p2}) \
                     AND created_at >= {ts} AND user_id = {user_id}"
                )
                .scalar::<i64>()
                .await?
            }
            None => {
                db::query!(
                    "SELECT COUNT(*) AS cnt FROM logs \
                     WHERE (description LIKE {p0} OR description LIKE {p1} OR description LIKE {p2}) \
                     AND user_id = {user_id}"
                )
                .scalar::<i64>()
                .await?
            }
        };
        Ok(cnt.unwrap_or(0))
    }

    pub async fn average_time() -> laravel::Result<Vec<ModerationAverageTimeRow>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(nodes.created_at, 'UTC', 'Europe/Paris')) AS year, \
             COUNT(*) AS cnt, \
             CAST(SUM(TIMESTAMPDIFF(SECOND, news.created_at, nodes.created_at)) AS SIGNED) AS duration, \
             STD(TIMESTAMPDIFF(SECOND, news.created_at, nodes.created_at)) AS std, \
             MIN(TIMESTAMPDIFF(SECOND, news.created_at, nodes.created_at)) AS min, \
             MAX(TIMESTAMPDIFF(SECOND, news.created_at, nodes.created_at)) AS max \
             FROM nodes, news \
             WHERE nodes.content_id = news.id AND nodes.content_type = 'News' \
             AND nodes.created_at >= '2011-01-01 00:00:00' \
             GROUP BY year ORDER BY year"
        )
        .select_as::<ModerationAverageTimeRow>()
        .await
    }

    pub async fn median_time(year: i32, offset: u64) -> laravel::Result<i64> {
        Ok(db::query!(
            "SELECT TIMESTAMPDIFF(SECOND, news.created_at, nodes.created_at) AS duration \
             FROM nodes, news \
             WHERE nodes.content_id = news.id AND nodes.content_type = 'News' \
             AND YEAR(CONVERT_TZ(nodes.created_at, 'UTC', 'Europe/Paris')) = {year} \
             ORDER BY duration LIMIT {offset}, 1"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }

    pub async fn top_amr(only_am: bool) -> laravel::Result<Vec<TopAmrRow>> {
        if only_am {
            db::query!(
                "SELECT users.name, users.cached_slug, accounts.login, news.moderator_id, COUNT(*) AS cnt \
                 FROM nodes, news, users LEFT JOIN accounts ON accounts.user_id = users.id \
                 WHERE news.moderator_id IS NOT NULL AND nodes.content_id = news.id \
                 AND nodes.content_type = 'News' AND news.moderator_id = users.id \
                 AND (accounts.role = 'moderator' OR accounts.role = 'admin') \
                 GROUP BY news.moderator_id ORDER BY LOWER(accounts.login) ASC"
            )
            .select_as::<TopAmrRow>()
            .await
        } else {
            db::query!(
                "SELECT users.name, users.cached_slug, accounts.login, news.moderator_id, COUNT(*) AS cnt \
                 FROM nodes, news, users LEFT JOIN accounts ON accounts.user_id = users.id \
                 WHERE news.moderator_id IS NOT NULL AND nodes.content_id = news.id \
                 AND nodes.content_type = 'News' AND news.moderator_id = users.id \
                 GROUP BY news.moderator_id ORDER BY LOWER(accounts.login) ASC"
            )
            .select_as::<TopAmrRow>()
            .await
        }
    }

    pub async fn nb_moderations_since(user_id: i32, since: Option<Timestamp>) -> laravel::Result<i64> {
        let cnt = match since {
            Some(ts) => {
                db::query!(
                    "SELECT COUNT(*) AS cnt FROM nodes \
                     JOIN news ON nodes.content_id = news.id AND nodes.content_type = 'News' \
                     WHERE nodes.created_at >= {ts} AND news.moderator_id = {user_id}"
                )
                .scalar::<i64>()
                .await?
            }
            None => {
                db::query!(
                    "SELECT COUNT(*) AS cnt FROM nodes \
                     JOIN news ON nodes.content_id = news.id AND nodes.content_type = 'News' \
                     WHERE news.moderator_id = {user_id}"
                )
                .scalar::<i64>()
                .await?
            }
        };
        Ok(cnt.unwrap_or(0))
    }

    pub async fn nb_editions_since(user_id: i32, since: Option<Timestamp>) -> laravel::Result<i64> {
        let cnt = match since {
            Some(ts) => {
                db::query!(
                    "SELECT COUNT(*) AS cnt FROM news_versions WHERE user_id = {user_id} AND created_at >= {ts}"
                )
                .scalar::<i64>()
                .await?
            }
            None => {
                db::query!("SELECT COUNT(*) AS cnt FROM news_versions WHERE user_id = {user_id}")
                    .scalar::<i64>()
                    .await?
            }
        };
        Ok(cnt.unwrap_or(0))
    }

    pub async fn moderated_news_since(since: Option<Timestamp>) -> laravel::Result<i64> {
        let cnt = match since {
            Some(ts) => {
                db::query!(
                    "SELECT COUNT(*) AS cnt FROM news WHERE (state = 'published' OR state = 'refused') AND created_at >= {ts}"
                )
                .scalar::<i64>()
                .await?
            }
            None => {
                db::query!("SELECT COUNT(*) AS cnt FROM news WHERE (state = 'published' OR state = 'refused')")
                    .scalar::<i64>()
                    .await?
            }
        };
        Ok(cnt.unwrap_or(0))
    }

    pub async fn last_news_at(user_id: i32) -> laravel::Result<Option<LastNewsAtRow>> {
        db::query!(
            "SELECT MAX(DATE(news.created_at)) AS last, \
             (TO_DAYS(NOW()) - TO_DAYS(MAX(news.created_at))) AS days \
             FROM news, nodes \
             WHERE nodes.content_type = 'News' AND news.id = nodes.content_id \
             AND state = 'published' AND user_id = {user_id}"
        )
        .select_one_as::<LastNewsAtRow>()
        .await
    }

    pub async fn news_by_week(user_id: i32) -> laravel::Result<Option<NewsByWeekRow>> {
        db::query!(
            "SELECT COUNT(news.created_at) AS cnt, WEEK(NOW(), 3) AS weeks \
             FROM news, nodes \
             WHERE nodes.content_type = 'News' AND news.id = nodes.content_id \
             AND state = 'published' AND YEAR(CONVERT_TZ(news.created_at, 'UTC', 'Europe/Paris')) = YEAR(NOW()) \
             AND user_id = {user_id}"
        )
        .select_one_as::<NewsByWeekRow>()
        .await
    }

    pub async fn news_this_year() -> laravel::Result<i64> {
        Ok(db::query!(
            "SELECT COUNT(*) AS cnt FROM news, nodes \
             WHERE nodes.content_type = 'News' AND news.id = nodes.content_id \
             AND state = 'published' AND YEAR(CONVERT_TZ(news.created_at, 'UTC', 'Europe/Paris')) = YEAR(NOW())"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }

    pub async fn amr_news_this_year() -> laravel::Result<i64> {
        Ok(db::query!(
            "SELECT COUNT(*) AS cnt FROM news, nodes, accounts \
             WHERE nodes.content_type = 'News' AND news.id = nodes.content_id \
             AND state = 'published' AND YEAR(CONVERT_TZ(news.created_at, 'UTC', 'Europe/Paris')) = YEAR(NOW()) \
             AND accounts.user_id = nodes.user_id AND (accounts.role = 'moderator' OR accounts.role = 'admin')"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }
}

// =============================================================================
// Statistics::Prizes & Statistics::Tops (`prizes.rb`, `tops.rb`)
// =============================================================================

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct PrizeNodeRow {
    pub node_id: i32,
    pub content_id: i32,
    pub content_type: String,
    pub user_id: Option<i32>,
    pub score: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct PrizeUserScoreRow {
    pub user_id: i32,
    pub score: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct LongestNewsRow {
    pub id: i32,
    pub title: String,
    pub cached_slug: String,
    pub total: i64,
}

pub struct PrizesStats;

impl PrizesStats {
    pub async fn best_score(
        kind: ContentKind,
        start: Timestamp,
        end: Timestamp,
        limit: u64,
    ) -> laravel::Result<Vec<PrizeNodeRow>> {
        let content_type = kind.as_str();
        db::query!(
            "SELECT id AS node_id, content_id, content_type, user_id, CAST(score AS SIGNED) AS score \
             FROM nodes \
             WHERE content_type = {content_type} AND created_at >= {start} AND created_at < {end} \
             AND public = 1 AND user_id IS NOT NULL \
             ORDER BY score DESC LIMIT {limit}"
        )
        .select_as::<PrizeNodeRow>()
        .await
    }

    pub async fn sum_comments_score(
        kind: ContentKind,
        start: Timestamp,
        end: Timestamp,
        limit: u64,
    ) -> laravel::Result<Vec<PrizeNodeRow>> {
        let content_type = kind.as_str();
        db::query!(
            "SELECT nodes.id AS node_id, nodes.content_id, nodes.content_type, nodes.user_id, \
             CAST(SUM(comments.score) AS SIGNED) AS score \
             FROM nodes INNER JOIN comments ON comments.node_id = nodes.id \
             WHERE nodes.content_type = {content_type} AND nodes.created_at >= {start} AND nodes.created_at < {end} \
             AND nodes.public = 1 AND nodes.user_id IS NOT NULL \
             GROUP BY comments.node_id ORDER BY score DESC LIMIT {limit}"
        )
        .select_as::<PrizeNodeRow>()
        .await
    }

    pub async fn longest_news(start: Timestamp, end: Timestamp, limit: u64) -> laravel::Result<Vec<LongestNewsRow>> {
        db::query!(
            "SELECT news.id, news.title, news.cached_slug, \
             CAST(LENGTH(news.body) + LENGTH(news.second_part) AS SIGNED) AS total \
             FROM news JOIN nodes ON nodes.content_id = news.id \
             WHERE nodes.content_type = 'News' AND nodes.created_at >= {start} AND nodes.created_at < {end} \
             AND nodes.public = 1 AND nodes.user_id IS NOT NULL \
             ORDER BY total DESC LIMIT {limit}"
        )
        .select_as::<LongestNewsRow>()
        .await
    }

    pub async fn top_authors(
        kind: ContentKind,
        start: Timestamp,
        end: Timestamp,
        limit: u64,
    ) -> laravel::Result<Vec<PrizeUserScoreRow>> {
        let content_type = kind.as_str();
        db::query!(
            "SELECT user_id, COUNT(*) AS score \
             FROM nodes \
             WHERE content_type = {content_type} AND created_at >= {start} AND created_at < {end} \
             AND public = 1 AND user_id IS NOT NULL \
             GROUP BY user_id ORDER BY score DESC LIMIT {limit}"
        )
        .select_as::<PrizeUserScoreRow>()
        .await
    }

    pub async fn top_commenters(
        kind: ContentKind,
        start: Timestamp,
        end: Timestamp,
        limit: u64,
    ) -> laravel::Result<Vec<PrizeUserScoreRow>> {
        let content_type = kind.as_str();
        db::query!(
            "SELECT comments.user_id AS user_id, COUNT(*) AS score \
             FROM nodes INNER JOIN comments ON comments.node_id = nodes.id \
             WHERE nodes.content_type = {content_type} \
             AND comments.created_at >= {start} AND comments.created_at < {end} \
             AND comments.state = 'published' AND comments.user_id IS NOT NULL \
             GROUP BY comments.user_id ORDER BY score DESC LIMIT {limit}"
        )
        .select_as::<PrizeUserScoreRow>()
        .await
    }
}

pub struct TopsStats;

impl TopsStats {
    pub async fn top_authors(
        kind: ContentKind,
        since: Option<Timestamp>,
        limit: u64,
    ) -> laravel::Result<Vec<PrizeUserScoreRow>> {
        let content_type = kind.as_str();
        match since {
            Some(ts) => {
                db::query!(
                    "SELECT user_id, COUNT(*) AS score FROM nodes \
                     WHERE content_type = {content_type} AND created_at >= {ts} \
                     AND public = 1 AND user_id IS NOT NULL AND user_id != 1 \
                     GROUP BY user_id ORDER BY score DESC LIMIT {limit}"
                )
                .select_as::<PrizeUserScoreRow>()
                .await
            }
            None => {
                db::query!(
                    "SELECT user_id, COUNT(*) AS score FROM nodes \
                     WHERE content_type = {content_type} \
                     AND public = 1 AND user_id IS NOT NULL AND user_id != 1 \
                     GROUP BY user_id ORDER BY score DESC LIMIT {limit}"
                )
                .select_as::<PrizeUserScoreRow>()
                .await
            }
        }
    }
}

// =============================================================================
// Statistics::Redaction (`app/models/statistics/redaction.rb`)
// =============================================================================

pub struct RedactionStats;

impl RedactionStats {
    pub async fn top(since: Option<Timestamp>, limit: u64) -> laravel::Result<Vec<UserCountRow>> {
        match since {
            Some(ts) => {
                db::query!(
                    "SELECT users.name, users.cached_slug, COUNT(*) AS cnt \
                     FROM news JOIN news_versions ON news.id = news_versions.news_id \
                     JOIN users ON users.id = news_versions.user_id \
                     WHERE news_versions.created_at < news.submitted_at AND news_versions.created_at >= {ts} \
                     GROUP BY users.id ORDER BY cnt DESC LIMIT {limit}"
                )
                .select_as::<UserCountRow>()
                .await
            }
            None => {
                db::query!(
                    "SELECT users.name, users.cached_slug, COUNT(*) AS cnt \
                     FROM news JOIN news_versions ON news.id = news_versions.news_id \
                     JOIN users ON users.id = news_versions.user_id \
                     WHERE news_versions.created_at < news.submitted_at \
                     GROUP BY users.id ORDER BY cnt DESC LIMIT {limit}"
                )
                .select_as::<UserCountRow>()
                .await
            }
        }
    }

    pub async fn top_created(since: Timestamp, limit: u64) -> laravel::Result<Vec<UserCountRow>> {
        db::query!(
            "SELECT users.name, users.cached_slug, COUNT(*) AS cnt \
             FROM news JOIN nodes ON news.id = nodes.content_id AND nodes.content_type = 'News' \
             JOIN users ON users.id = nodes.user_id \
             WHERE news.created_at >= {since} \
             GROUP BY users.id ORDER BY cnt DESC LIMIT {limit}"
        )
        .select_as::<UserCountRow>()
        .await
    }

    pub async fn top_edited(since: Timestamp, limit: u64) -> laravel::Result<Vec<UserCountRow>> {
        db::query!(
            "SELECT users.name, users.cached_slug, COUNT(DISTINCT news_id) AS cnt \
             FROM users JOIN news_versions ON users.id = news_versions.user_id \
             WHERE news_versions.created_at >= {since} \
             GROUP BY users.id ORDER BY cnt DESC LIMIT {limit}"
        )
        .select_as::<UserCountRow>()
        .await
    }
}

// =============================================================================
// Statistics::Tags (`app/models/statistics/tags.rb`)
// =============================================================================

pub struct TagsStats;

impl TagsStats {
    pub async fn total_tags() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM tags")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn public_tags() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM tags WHERE public = 1")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn max_taggings_count(is_public: bool) -> laravel::Result<i64> {
        Ok(
            db::query!("SELECT MAX(taggings_count) AS max_cnt FROM tags WHERE public = {is_public}")
                .scalar::<Option<i64>>()
                .await?
                .flatten()
                .unwrap_or(0),
        )
    }

    pub async fn avg_taggings_count(is_public: bool) -> laravel::Result<i64> {
        Ok(
            db::query!("SELECT CAST(AVG(taggings_count) AS SIGNED) AS avg_cnt FROM tags WHERE public = {is_public}")
                .scalar::<Option<i64>>()
                .await?
                .flatten()
                .unwrap_or(0),
        )
    }

    pub async fn taggings_by_type() -> laravel::Result<Vec<ContentTypeCount>> {
        db::query!(
            "SELECT content_type, COUNT(*) AS cnt \
             FROM taggings, nodes WHERE taggings.node_id = nodes.id AND nodes.public = 1 \
             GROUP BY content_type"
        )
        .select_as::<ContentTypeCount>()
        .await
    }

    pub async fn taggings_by_year() -> laravel::Result<Vec<YearContentTypeCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(taggings.created_at, 'UTC', 'Europe/Paris')) AS year, content_type, COUNT(*) AS cnt \
             FROM taggings, nodes WHERE taggings.node_id = nodes.id AND nodes.public = 1 \
             GROUP BY year, content_type ORDER BY year, content_type"
        )
        .select_as::<YearContentTypeCount>()
        .await
    }

    pub async fn taggings_by_month() -> laravel::Result<Vec<MonthContentTypeCount>> {
        db::query!(
            "SELECT DATE_FORMAT(CONVERT_TZ(taggings.created_at, 'UTC', 'Europe/Paris'), '%Y%m') AS month, \
             content_type, COUNT(*) AS cnt \
             FROM taggings, nodes \
             WHERE taggings.node_id = nodes.id \
             AND taggings.created_at > DATE_SUB(DATE_SUB(CURDATE(), INTERVAL 1 YEAR), INTERVAL DAY(CURDATE()) - 1 DAY) \
             AND nodes.public = 1 \
             GROUP BY month, content_type ORDER BY month ASC, content_type"
        )
        .select_as::<MonthContentTypeCount>()
        .await
    }

    pub async fn taggings_by_day() -> laravel::Result<Vec<WeekdayCount>> {
        db::query!(
            "SELECT DAYNAME(CONVERT_TZ(taggings.created_at, 'UTC', 'Europe/Paris')) AS d, \
             WEEKDAY(CONVERT_TZ(taggings.created_at, 'UTC', 'Europe/Paris')) AS day, \
             COUNT(*) AS cnt \
             FROM taggings, nodes WHERE taggings.node_id = nodes.id AND nodes.public = 1 \
             GROUP BY d, day ORDER BY day ASC"
        )
        .select_as::<WeekdayCount>()
        .await
    }
}

// =============================================================================
// Statistics::Tracker (`app/models/statistics/tracker.rb`)
// =============================================================================

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct TrackerYearStateRow {
    pub year: i32,
    pub state: String,
    pub cnt: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct TrackerMonthSpanRow {
    pub state: String,
    pub created: String,
    pub updated: String,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct CategoryCountRow {
    pub name: String,
    pub cnt: i64,
}

pub struct TrackerStats;

impl TrackerStats {
    pub async fn states() -> laravel::Result<BTreeMap<String, i64>> {
        let mut map = BTreeMap::from([
            ("opened".to_owned(), 0),
            ("invalid".to_owned(), 0),
            ("fixed".to_owned(), 0),
        ]);
        let rows = db::query!(
            "SELECT state, COUNT(*) AS cnt FROM trackers, nodes \
             WHERE nodes.content_id = trackers.id AND nodes.content_type = 'Tracker' AND public = 1 \
             GROUP BY state"
        )
        .select_as::<NewsStateCount>()
        .await?;
        let mut total = 0i64;
        for row in rows {
            total += row.cnt;
            map.insert(row.state, row.cnt);
        }
        map.insert("total".to_owned(), total);
        Ok(map)
    }

    pub async fn median_resolution_days(fixed_count: i64) -> laravel::Result<i64> {
        let median = u64::try_from((fixed_count / 2).max(0)).unwrap_or(0);
        let secs = db::query!(
            "SELECT (UNIX_TIMESTAMP(trackers.updated_at) - UNIX_TIMESTAMP(trackers.created_at)) AS duration \
             FROM trackers, nodes \
             WHERE state = 'fixed' AND nodes.content_id = trackers.id AND nodes.content_type = 'Tracker' AND public = 1 \
             ORDER BY duration DESC LIMIT {median}, 1"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0);
        Ok(secs / 86_400)
    }

    pub async fn average_resolution_days() -> laravel::Result<i64> {
        let secs = db::query!(
            "SELECT CAST(AVG(UNIX_TIMESTAMP(trackers.updated_at) - UNIX_TIMESTAMP(trackers.created_at)) AS SIGNED) AS avg_dur \
             FROM trackers, nodes \
             WHERE state = 'fixed' AND nodes.content_id = trackers.id AND nodes.content_type = 'Tracker' AND public = 1"
        )
        .scalar::<Option<i64>>()
        .await?
        .flatten()
        .unwrap_or(0);
        Ok(secs / 86_400)
    }

    pub async fn distinct_users() -> laravel::Result<i64> {
        Ok(db::query!(
            "SELECT COUNT(DISTINCT(user_id)) AS cnt FROM nodes WHERE content_type = 'Tracker' AND public = 1"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }

    pub async fn top_reporters() -> laravel::Result<Vec<UserCountRow>> {
        db::query!(
            "SELECT users.name, users.cached_slug, COUNT(*) AS cnt \
             FROM nodes JOIN users ON nodes.user_id = users.id \
             WHERE nodes.content_type = 'Tracker' AND nodes.public = 1 \
             GROUP BY user_id ORDER BY cnt DESC LIMIT 10"
        )
        .select_as::<UserCountRow>()
        .await
    }

    pub async fn good_workers() -> laravel::Result<Vec<UserCountRow>> {
        db::query!(
            "SELECT users.name, users.cached_slug, COUNT(*) AS cnt \
             FROM trackers JOIN users ON trackers.assigned_to_user_id = users.id \
             WHERE (state = 'fixed' OR state = 'invalid') \
             GROUP BY assigned_to_user_id ORDER BY cnt DESC"
        )
        .select_as::<UserCountRow>()
        .await
    }

    pub async fn by_year() -> laravel::Result<Vec<TrackerYearStateRow>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(trackers.created_at, 'UTC', 'Europe/Paris')) AS year, state, COUNT(*) AS cnt \
             FROM trackers, nodes \
             WHERE nodes.content_id = trackers.id AND nodes.content_type = 'Tracker' AND public = 1 \
             GROUP BY year, state ORDER BY year, state"
        )
        .select_as::<TrackerYearStateRow>()
        .await
    }

    pub async fn by_month() -> laravel::Result<Vec<TrackerMonthSpanRow>> {
        db::query!(
            "SELECT state, \
             DATE_FORMAT(CONVERT_TZ(trackers.created_at, 'UTC', 'Europe/Paris'), '%Y%m') AS created, \
             DATE_FORMAT(trackers.updated_at, '%Y%m') AS updated \
             FROM trackers, nodes \
             WHERE nodes.content_id = trackers.id AND nodes.content_type = 'Tracker' AND public = 1"
        )
        .select_as::<TrackerMonthSpanRow>()
        .await
    }

    pub async fn by_category() -> laravel::Result<Vec<CategoryCountRow>> {
        db::query!(
            "SELECT categories.title AS name, COUNT(*) AS cnt \
             FROM trackers, nodes, categories \
             WHERE trackers.category_id = categories.id AND nodes.content_id = trackers.id \
             AND nodes.content_type = 'Tracker' AND public = 1 \
             GROUP BY categories.id ORDER BY categories.title"
        )
        .select_as::<CategoryCountRow>()
        .await
    }
}

// =============================================================================
// Statistics::Users (`app/models/statistics/users.rb`)
// =============================================================================

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct NoVisitStats {
    pub avg: Decimal,
    pub stddev: Decimal,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct KarmaBucketRow {
    pub sign: i32,
    pub k: i64,
    pub cnt: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct StyleCountRow {
    pub stylesheet: Option<String>,
    pub cnt: i64,
}

#[derive(Clone, Debug, Serialize, db::FromRow)]
pub struct AccountStateSlotRow {
    pub slot: Option<i64>,
    pub cnt: i64,
    pub inactive: i64,
    pub recent: i64,
}

pub struct UsersStats;

impl UsersStats {
    pub const KARMA_BASE: i32 = 2;
    pub const ACCOUNT_SLOT: i32 = 10_000;

    pub async fn nb_users() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM users")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn nb_accounts() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM accounts")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn nb_recently_seen_accounts() -> laravel::Result<i64> {
        Ok(db::query!(
            "SELECT COUNT(*) AS cnt FROM accounts \
             WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive'"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }

    pub async fn nb_waiting_accounts() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM accounts WHERE confirmed_at IS NULL")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn nb_closed_accounts() -> laravel::Result<i64> {
        Ok(db::query!("SELECT COUNT(*) AS cnt FROM accounts WHERE role = 'inactive'")
            .scalar::<i64>()
            .await?
            .unwrap_or(0))
    }

    pub async fn no_visit() -> laravel::Result<Option<NoVisitStats>> {
        db::query!(
            "SELECT IFNULL(ROUND(AVG(TO_DAYS(CURRENT_TIMESTAMP) - TO_DAYS(last_seen_on)), 1), 0) AS avg, \
             IFNULL(ROUND(SQRT(VAR_POP(TO_DAYS(CURRENT_TIMESTAMP) - TO_DAYS(last_seen_on))), 1), 0) AS stddev \
             FROM accounts \
             WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive'"
        )
        .select_one_as::<NoVisitStats>()
        .await
    }

    pub async fn nb_content_authors(days: Option<i32>, kind: Option<ContentKind>) -> laravel::Result<Vec<ContentTypeCount>> {
        match (days, kind) {
            (Some(d), Some(k)) => {
                let ct = k.as_str();
                db::query!(
                    "SELECT content_type, COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM nodes JOIN accounts ON nodes.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
                     AND nodes.created_at > DATE_SUB(CURDATE(), INTERVAL {d} DAY) AND content_type = {ct} \
                     GROUP BY content_type"
                )
                .select_as::<ContentTypeCount>()
                .await
            }
            (Some(d), None) => {
                db::query!(
                    "SELECT content_type, COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM nodes JOIN accounts ON nodes.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
                     AND nodes.created_at > DATE_SUB(CURDATE(), INTERVAL {d} DAY) \
                     GROUP BY content_type"
                )
                .select_as::<ContentTypeCount>()
                .await
            }
            (None, Some(k)) => {
                let ct = k.as_str();
                db::query!(
                    "SELECT content_type, COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM nodes JOIN accounts ON nodes.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
                     AND content_type = {ct} \
                     GROUP BY content_type"
                )
                .select_as::<ContentTypeCount>()
                .await
            }
            (None, None) => {
                db::query!(
                    "SELECT content_type, COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM nodes JOIN accounts ON nodes.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
                     GROUP BY content_type"
                )
                .select_as::<ContentTypeCount>()
                .await
            }
        }
    }

    pub async fn nb_comment_authors(days: Option<i32>) -> laravel::Result<i64> {
        let cnt = match days {
            Some(d) => {
                db::query!(
                    "SELECT COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM comments JOIN accounts ON comments.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
                     AND comments.created_at > DATE_SUB(CURDATE(), INTERVAL {d} DAY)"
                )
                .scalar::<i64>()
                .await?
            }
            None => {
                db::query!(
                    "SELECT COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM comments JOIN accounts ON comments.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive'"
                )
                .scalar::<i64>()
                .await?
            }
        };
        Ok(cnt.unwrap_or(0))
    }

    pub async fn nb_tag_authors(days: Option<i32>) -> laravel::Result<i64> {
        let cnt = match days {
            Some(d) => {
                db::query!(
                    "SELECT COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM taggings JOIN accounts ON taggings.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
                     AND taggings.created_at > DATE_SUB(CURDATE(), INTERVAL {d} DAY)"
                )
                .scalar::<i64>()
                .await?
            }
            None => {
                db::query!(
                    "SELECT COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM taggings JOIN accounts ON taggings.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive'"
                )
                .scalar::<i64>()
                .await?
            }
        };
        Ok(cnt.unwrap_or(0))
    }

    pub async fn nb_news_versions_authors(days: Option<i32>) -> laravel::Result<i64> {
        let cnt = match days {
            Some(d) => {
                db::query!(
                    "SELECT COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM news_versions JOIN accounts ON news_versions.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
                     AND news_versions.created_at > DATE_SUB(CURDATE(), INTERVAL {d} DAY)"
                )
                .scalar::<i64>()
                .await?
            }
            None => {
                db::query!(
                    "SELECT COUNT(DISTINCT(accounts.user_id)) AS cnt \
                     FROM news_versions JOIN accounts ON news_versions.user_id = accounts.user_id \
                     WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive'"
                )
                .scalar::<i64>()
                .await?
            }
        };
        Ok(cnt.unwrap_or(0))
    }

    pub async fn preference_count(bit: i32) -> laravel::Result<i64> {
        Ok(db::query!(
            "SELECT COUNT(*) AS cnt FROM accounts \
             WHERE (preferences & {bit}) != 0 \
             AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive'"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }

    pub async fn accounts_with_no_contents() -> laravel::Result<i64> {
        let mask = AccountPreferences::LEGACY_HOME_MASK;
        Ok(db::query!(
            "SELECT COUNT(*) AS cnt FROM accounts \
             WHERE (preferences & {mask}) = 0 \
             AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive'"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or(0))
    }

    pub async fn by_karma() -> laravel::Result<Vec<KarmaBucketRow>> {
        let base = Self::KARMA_BASE;
        db::query!(
            "SELECT SIGN(karma) AS sign, CAST(FLOOR(LOG({base}, ABS(karma) + 1E-99)) AS SIGNED) AS k, COUNT(*) AS cnt \
             FROM accounts \
             WHERE karma IS NOT NULL AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
             GROUP BY sign, k ORDER BY sign ASC, sign * k ASC"
        )
        .select_as::<KarmaBucketRow>()
        .await
    }

    pub async fn by_style() -> laravel::Result<Vec<StyleCountRow>> {
        db::query!(
            "SELECT TRIM(stylesheet) AS stylesheet, COUNT(*) AS cnt \
             FROM accounts \
             WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
             GROUP BY stylesheet HAVING cnt > 2 ORDER BY cnt DESC"
        )
        .select_as::<StyleCountRow>()
        .await
    }

    pub async fn by_year() -> laravel::Result<Vec<YearCount>> {
        db::query!(
            "SELECT YEAR(CONVERT_TZ(accounts.created_at, 'UTC', 'Europe/Paris')) AS year, COUNT(*) AS cnt \
             FROM accounts \
             WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
             GROUP BY year ORDER BY year ASC"
        )
        .select_as::<YearCount>()
        .await
    }

    pub async fn by_state() -> laravel::Result<Vec<AccountStateSlotRow>> {
        let slot_size = Self::ACCOUNT_SLOT;
        db::query!(
            "SELECT (user_id DIV {slot_size}) AS slot, COUNT(*) AS cnt, \
             (role = 'inactive') AS inactive, \
             IFNULL(last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY), 0) AS recent \
             FROM accounts \
             GROUP BY slot, inactive, recent ORDER BY slot ASC, inactive ASC, recent ASC"
        )
        .select_as::<AccountStateSlotRow>()
        .await
    }

    pub async fn top_email_domains() -> laravel::Result<Vec<LabelCountRow>> {
        db::query!(
            "SELECT SUBSTRING_INDEX(SUBSTRING_INDEX(email, '@', -1), '.', 1) AS label, COUNT(*) AS cnt \
             FROM accounts \
             WHERE last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
             GROUP BY label HAVING cnt > 3 ORDER BY cnt DESC LIMIT 10"
        )
        .select_as::<LabelCountRow>()
        .await
    }

    pub async fn top_xmpp_domains() -> laravel::Result<Vec<LabelCountRow>> {
        db::query!(
            "SELECT SUBSTRING_INDEX(jabber_id, '@', -1) AS label, COUNT(*) AS cnt \
             FROM accounts LEFT JOIN users ON accounts.user_id = users.id \
             WHERE jabber_id LIKE '%@%' AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
             GROUP BY label HAVING cnt > 3 ORDER BY cnt DESC LIMIT 10"
        )
        .select_as::<LabelCountRow>()
        .await
    }

    pub async fn top_mastodon_domains() -> laravel::Result<Vec<LabelCountRow>> {
        db::query!(
            "SELECT SUBSTRING_INDEX(SUBSTRING(mastodon_url, 9), '/', 1) AS label, COUNT(*) AS cnt \
             FROM accounts LEFT JOIN users ON accounts.user_id = users.id \
             WHERE mastodon_url LIKE 'https://%/%' AND last_seen_on > DATE_SUB(CURDATE(), INTERVAL 90 DAY) AND role <> 'inactive' \
             GROUP BY label HAVING cnt > 3 ORDER BY cnt DESC LIMIT 10"
        )
        .select_as::<LabelCountRow>()
        .await
    }
}
