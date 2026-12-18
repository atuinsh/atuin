#![deny(unsafe_code)]

#[macro_use]
extern crate tracing;

#[cfg(feature = "sync")]
pub mod api_client;
#[cfg(feature = "sync")]
pub mod auth;
#[cfg(feature = "hub")]
pub mod hub;

#[cfg(feature = "ai")]
pub mod ai_session;
pub mod database;
pub mod dotfiles;
pub mod history;
mod i18n;
pub mod import;
pub mod key_file;
pub mod kv;
pub mod legacy_migration;
pub mod logout;
pub mod logs;
#[cfg(feature = "octavo")]
pub mod lua_config;
pub mod meta;
pub mod ordering;
pub mod packfile;
pub mod plugin;
pub mod record;
pub mod scripts;
pub mod settings;
mod sqlite_errors;
pub mod stores;
pub mod theme;
pub mod time_range;
pub mod tui;
