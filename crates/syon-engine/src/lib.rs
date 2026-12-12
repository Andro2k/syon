//! Ensamblado de SYON: aquí viven las piezas que conectan los puertos de `syon-app` con
//! el mundo real. Por ahora, el arranque, el bus de eventos, las rutas de datos, el registro de diagnóstico, el runtime asíncrono y
//! el registro de conectores de plataforma.

#![warn(missing_docs)]

mod avatars;
mod chat;
mod commands;
mod connectors;
mod credentials;
mod engine;
mod event_bus;
mod images;
mod kick_session;
mod log_file;
mod logging;
mod login;
mod music;
mod overlay;
mod overlay_chat;
mod overlay_token;
mod panic_hook;
mod paths;
mod platforms;
mod redact;
mod reward_catalog;
mod rewards;
mod settings_loading;
mod subscriber;
mod tts;
mod voices;
mod webhook_events;
mod webhooks;
mod widgets;

pub use chat::{ChatHandle, SendResult};
pub use commands::check_pattern;
pub use credentials::{AppCredentials, PlatformCredentials};
pub use engine::{Engine, StartError};
pub use event_bus::EventBus;
pub use logging::{LoggingConfig, LoggingError, init as init_logging};
pub use login::{LoginError, LoginOutcome};
pub use music::{
    BlockingMusic, MusicError, MusicHandle, NowPlayingInfo, PlaylistError, PlaylistPlay, Requested,
};
pub use overlay::{OverlayPage, OverlayUrls, overlay_urls};
pub use overlay_token::{OverlayTokenFileError, load_or_create as load_or_create_overlay_token};
pub use paths::{AppPaths, PathsError};
pub use platforms::{
    CatalogStart, CatalogStartError, PlatformStart, PlatformStartError, PlatformStartWarning,
    required_scopes,
};
pub use rewards::{LogOverlay, RewardObserver, RewardOutcome, RewardService};
pub use subscriber::SubscriberStats;
pub use tts::TtsHandle;
pub use voices::Voices;
pub use webhook_events::{generate_webhook_secret, new_webhook_endpoint_id, webhook_test_event};
pub use webhooks::{WebhookStats, WebhookTestReport};
