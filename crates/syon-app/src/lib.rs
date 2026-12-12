//! Puertos y casos de uso de SYON. Solo depende de `syon-domain`; los adaptadores
//! implementan estos traits en otros crates.

#![warn(missing_docs)]

mod avatar_directory;
mod avatar_fetcher;
mod avatar_resolver;
mod avatar_store;
mod backoff;
mod chat_content;
mod chat_sender;
mod command_rules;
mod cover_store;
mod credential_store;
mod event_sink;
mod image_store;
mod music;
mod music_player;
mod music_source;
mod music_store;
mod overlay;
mod platform_connector;
mod reward_admin;
mod reward_catalog;
mod rewards;
mod settings;
mod settings_store;
mod tts;
mod ui_settings;
mod voice;
mod webhooks;
mod widgets;

pub use avatar_directory::{
    AvatarDirectory, AvatarLookupError, AvatarLookupFuture, AvatarUrl, MAX_LOOKUP_BATCH,
    is_trusted_avatar_url,
};
pub use avatar_fetcher::{AvatarFetchError, AvatarFetchFuture, AvatarFetcher, FetchedAvatar};
pub use avatar_resolver::{AvatarResolver, FAILURE_RETRY_MS, MISSING_RETRY_MS, Resolution};
pub use avatar_store::{
    AVATAR_KEEP_FOR_MS, AVATAR_REFRESH_AFTER_MS, AvatarFormat, AvatarKey, AvatarStore,
    AvatarStoreError, MAX_AVATAR_BYTES, StoredAvatar, prune_cutoff,
};
pub use backoff::{Backoff, STABLE_AFTER};
pub use chat_content::{ChatSegment, emote_image_url, split_message};
pub use chat_sender::{ChatSender, ChatText, MAX_CHAT_LENGTH, SendError, SendFuture, SentMessage};
pub use command_rules::{MAX_COMMAND_COOLDOWN_SECONDS, check_command, check_commands};
pub use cover_store::{CoverStore, cover_download_url, is_trusted_cover_url};
pub use credential_store::{CredentialError, CredentialStore, Credentials};
pub use event_sink::EventSink;
pub use image_store::{EmoteImage, ImageError, ImageFuture, ImageStore, MAX_IMAGE_BYTES};
pub use music::{
    EnqueueError, HISTORY_LIMIT, HistoryEntry, MAX_QUERY_CHARS, MusicLimits, MusicQuery,
    MusicQueue, PlayOutcome, QueryError, QueueEntry, Requester, Track, VIDEO_ID_LEN, VideoId,
    classify_music_query,
};
pub use music_player::{MAX_VOLUME, MusicPlayFuture, MusicPlayer, MusicPlayerError, TrackAudio};
pub use music_source::{TrackSource, TrackSourceError, TrackSourceFuture};
pub use music_store::{
    MAX_PLAYLIST_NAME_CHARS, MAX_PLAYLIST_TRACKS, MusicState, MusicStore, MusicStoreError,
    Playlist, PlaylistNameError, PlaylistSummary, TopTrack,
};
pub use overlay::{
    NowPlaying, OverlayChatLine, OverlayEvent, OverlayPublisher, OverlayToken, OverlayTokenError,
};
pub use platform_connector::{ConnectionStatus, PlatformConnector};
pub use reward_admin::{
    Added, AdminError, AdminNote, DurationChange, Edited, MappingEdit, NewMapping, add_mapping,
    edit_mapping, load_editable, remove_mapping,
};
pub use reward_catalog::{
    CatalogError, CatalogFuture, CreateFuture, NewReward, PlatformReward, RewardCatalog,
    sort_rewards,
};
pub use rewards::{
    AlertOverlay, MediaKind, OverlayError, RewardAlert, RewardBook, RewardDisplay, RewardError,
    RewardKey, RewardMapping, RewardPosition, RewardReplaceError, RewardStore, RewardStoreError,
    RewardsLoad, THUMBNAIL_MAX_SIZE, ThumbnailError, ThumbnailFuture, ThumbnailGenerator,
    thumbnail_file_name,
};
pub use settings::{
    ChatCommand, ChatSettings, ChatUserFilter, KickSettings, LogLevel, LoggingSettings,
    MinimumChatRole, MusicCommandNames, MusicSettings, OverlayAppearanceSettings,
    OverlayChatSettings, OverlayChattersSettings, OverlayComboSettings, OverlayExplosionSettings,
    OverlaySettings, OverlayTheme, OverlayWidgetsSettings, SCHEMA_VERSION, Settings,
    TtsAudioSettings, TtsSettings, TtsSupertonicSettings, TwitchSettings,
};
pub use settings_store::{SettingsError, SettingsLoad, SettingsStore};
pub use tts::{
    AudioClip, AudioPlayer, MAX_SPEECH_CHARS, PlayError, PlayFuture, SpeechText, SynthFuture,
    TtsEngine, TtsError,
};
pub use ui_settings::UiSettings;
pub use voice::{VoiceEntry, VoiceGender};
pub use webhooks::{
    DeliveryResponse, MAX_WEBHOOK_NAME_CHARS, SUBSCRIBABLE_WEBHOOK_EVENTS, WebhookEndpoint,
    WebhookEndpointError, WebhookEndpointStore, WebhookEvent, WebhookEventType, WebhookFormat,
    WebhookLane, WebhookListError, WebhookPlatform, WebhookSecret, WebhookSendFuture,
    WebhookSender, WebhookStoreError, WebhookUrl, WebhookValue, validate_endpoints,
};
pub use widgets::{
    ChatterCount, ChatterDay, ClockError, ClockPhase, ClockState, Countdown, DeathCounter,
    EmoteBurst, EmoteCombo, EmoteRef, PollState, Score, Shoutout, Stopwatch, TopChatters, Widget,
    WidgetEvent, WidgetPersistentState, WidgetStateError, WidgetStateStore,
};
