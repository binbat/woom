//! Meeting AI providers and their independent HTTP/WebSocket service.
mod client;
mod config;
mod keywords;
pub use keywords::{normalize as normalize_keywords, SpeechHints};
#[cfg(feature = "local-speech")]
pub mod local;
mod providers;
mod selection;
mod server;
mod service;
pub use selection::{Catalog, ModelOption, Selection};
pub use server::{serve, serve_router};
mod stream;

pub use client::Client;
pub use config::{CaptionSttProvider, Config, ConfigError};
pub use providers::Engine;
pub use service::router;

#[cfg(test)]
mod tests;
