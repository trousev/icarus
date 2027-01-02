//! The panel kit: the pieces every screen needs, in a crate a plugin page can use too.
//!
//! `i18n` is the one catalog (`locales/ru.json` of the panel), `parts` and `icons` are the
//! markup the screens share, and `http` is the transport. The panel re-exports all of them, so
//! its own code says `crate::tr` and a plugin page says `icarus_panel_kit::tr`.

pub mod alive;
pub mod chat;
pub mod chat_api;
pub mod credential;
pub mod http;
pub mod i18n;
pub mod icons;
pub mod js;
pub mod logo;
pub mod markdown;
pub mod mcp_auth;
pub mod parts;
pub mod resize;
pub mod share;
pub mod voice;

pub use i18n::{tr, trn, trp};
pub use share::ShareDialog;
