//! What runs before a panic aborts the process.

mod id;
mod registry;

pub use id::{AtomicHandlerId, HandlerId};
pub use registry::HandlerRegistry;

pub type Handler = Box<dyn FnOnce() + Send>;
