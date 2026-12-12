//! Una vista por pantalla de la interfaz. Cada una lee su parte de `UiState` y manda órdenes al `EngineBridge`; ninguna
//! espera al engine.

pub(crate) mod chat;
pub(crate) mod commands;
pub(crate) mod connect_dialog;
pub(crate) mod connections;
pub(crate) mod dashboard;
pub(crate) mod music;
pub(crate) mod rewards;
pub(crate) mod settings;
pub(crate) mod voice;
pub(crate) mod webhooks;
pub(crate) mod widgets;
