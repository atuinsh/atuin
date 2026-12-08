//! Word lists and other content that Wrapped scenes draw on.

pub mod game_art;
pub mod heading_art;
pub mod logotype;
pub mod painted_art;
#[cfg_attr(
    not(feature = "ai"),
    allow(dead_code, reason = "only the thread facts and the demo's slang use it")
)]
pub mod phrases;
pub mod same_age;
pub mod tool_years;
