//! Core LinuxFr.org application services ported from Ruby/Rails to Rust.
//!
//! Includes:
//! - [`pipeline`]: Wiki/Markdown-to-HTML pipeline (`pulldown-cmark`, `ammonia`, autolinks, `svgtex` HTTP hook, spoilers/syntax classes)
//! - [`truncator`]: `LFTruncator` / `html_truncator` HTML fragment truncation
//! - [`diff`]: Line/word HTML diffing (`htmldiff`) for `news_versions` and `wiki_versions`
//! - [`auth`]: Devise bcrypt verification, session/remember token helpers, and Canable ACLs
//! - [`oauth`]: Doorkeeper OAuth2 bearer lookup, authorization grants, and token issuance/revocation
//! - [`view_helpers`]: Custom MiniJinja filters & functions (`french_rails` dates, `pluralize_fr`, `avatar_url`, `truncate_html`, `number_with_delimiter`)

pub mod auth;
pub mod diff;
pub mod oauth;
pub mod pipeline;
pub mod truncator;
pub mod view_helpers;
