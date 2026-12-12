//! Modelos de la interfaz: el estado que dibujan las vistas ([diseño 016](../../../docs/designs/016-interfaz-gpui-kit.md),
//! sección 4).
//!
//! Solo guardan datos del engine y no deciden nada. No nombran a GPUI: se prueban sin abrir una ventana. El puente los
//! alimenta con [`UiMessage`] y la capa de GPUI (`bridge::gpui_point`) los envuelve en una entidad.

use crate::bridge::UiMessage;
use crate::toasts::{Toast, ToastQueue, command_changes, mapping_changes};
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use syon_app::{
    AvatarFormat, AvatarKey, ChatSettings, ConnectionStatus, EmoteImage, PlatformReward,
    PlaylistSummary, QueueEntry, RewardMapping, Settings, TopTrack, Track, VideoId, VoiceEntry,
    WebhookEndpoint, WebhookEventType, WebhookFormat, WebhookPlatform,
};
use syon_domain::{ChatEmote, ChatRoles, Event, EventKind, MessageId, Platform, Timestamp};
use syon_engine::{LoginOutcome, NowPlayingInfo, OverlayPage, WebhookTestReport};

/// Mensajes que conserva el chat: al llegar más, se descartan los más antiguos.
pub const CHAT_CAPACITY: usize = 5_000;
/// Canjes recientes que conserva la actividad de las recompensas.
pub const ACTIVITY_CAPACITY: usize = 50;
/// Plataformas que muestra la interfaz, en este orden.
pub const PLATFORMS: [Platform; 2] = [Platform::Kick, Platform::Twitch];

/// Posición de la plataforma en [`PLATFORMS`].
const fn platform_slot(platform: Platform) -> usize {
    match platform {
        Platform::Kick => 0,
        Platform::Twitch => 1,
    }
}

/// Una línea del chat, ya sin lo que la interfaz no dibuja.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    /// Plataforma de origen.
    pub platform: Platform,
    /// Identificador del mensaje; un borrado se refiere a él.
    pub id: MessageId,
    /// Nombre visible del autor.
    pub author: String,
    /// Identificador del autor en su plataforma, si el evento lo trae; con él se busca su avatar.
    pub author_id: Option<String>,
    /// Color del nombre (`#rrggbb`), si la plataforma lo indica.
    pub color: Option<String>,
    /// Roles del autor en el canal.
    pub roles: ChatRoles,
    /// `Some(true)` si lo escribió la cuenta propia.
    pub is_self: Option<bool>,
    /// Texto del mensaje.
    pub text: String,
    /// Emotes del texto, con desplazamientos en bytes.
    pub emotes: Vec<ChatEmote>,
    /// Cuándo lo recibió SYON.
    pub received_at: Timestamp,
    /// La plataforma lo borró: se dibuja tachado o atenuado.
    pub deleted: bool,
}

/// Qué plataformas muestra el chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatFilter {
    /// Todas.
    #[default]
    All,
    /// Solo una.
    Only(Platform),
}

impl ChatFilter {
    /// `true` si el filtro deja pasar mensajes de `platform`.
    pub fn admits(self, platform: Platform) -> bool {
        match self {
            Self::All => true,
            Self::Only(only) => only == platform,
        }
    }
}

/// Resultado de enviar un mensaje a una plataforma, para mostrarlo junto al campo de texto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSendReport {
    /// Plataforma destino.
    pub platform: Platform,
    /// `Err` lleva el motivo, en español.
    pub outcome: Result<(), String>,
}

/// El chat unificado con su tope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatModel {
    lines: VecDeque<ChatLine>,
    capacity: usize,
    evicted: u64,
    /// Descartados por el tope, por plataforma (en el orden de [`PLATFORMS`]).
    evicted_by: [u64; PLATFORMS.len()],
    filter: ChatFilter,
    last_send: Vec<ChatSendReport>,
}

impl ChatModel {
    /// Crea un chat vacío con ese tope (mínimo 1).
    pub fn new(capacity: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            capacity: capacity.max(1),
            evicted: 0,
            evicted_by: [0; PLATFORMS.len()],
            filter: ChatFilter::All,
            last_send: Vec::new(),
        }
    }

    /// Aplica un evento del bus: añade un mensaje de chat o marca como borrado el que dice el evento.
    /// Devuelve `true` si el chat cambió; el resto de eventos no lo tocan.
    pub fn apply(&mut self, event: &Event) -> bool {
        match &event.kind {
            EventKind::Chat(message) => {
                if self.lines.len() == self.capacity
                    && let Some(oldest) = self.lines.pop_front()
                {
                    self.evicted += 1;
                    self.evicted_by[platform_slot(oldest.platform)] += 1;
                }
                self.lines.push_back(ChatLine {
                    platform: event.platform,
                    id: message.id.clone(),
                    author: message.author.name.clone(),
                    author_id: message.author_id.clone(),
                    color: message.color.clone(),
                    roles: message.roles,
                    is_self: message.is_self,
                    text: message.text.clone(),
                    emotes: message.emotes.clone(),
                    received_at: event.received_at,
                    deleted: false,
                });
                true
            }
            EventKind::ChatMessageDeleted { id } => {
                // Se borra lo reciente: buscar desde el final.
                let line = self
                    .lines
                    .iter_mut()
                    .rev()
                    .find(|line| line.platform == event.platform && line.id == *id);
                match line {
                    Some(line) if !line.deleted => {
                        line.deleted = true;
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Cambia qué plataformas se muestran.
    pub fn set_filter(&mut self, filter: ChatFilter) {
        self.filter = filter;
    }

    /// Filtro activo.
    pub fn filter(&self) -> ChatFilter {
        self.filter
    }

    /// Mensajes guardados, sin mirar el filtro.
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// `true` si no hay ningún mensaje.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Mensajes guardados de `platform`, sin mirar el filtro.
    pub fn count_for(&self, platform: Platform) -> usize {
        self.lines
            .iter()
            .filter(|line| line.platform == platform)
            .count()
    }

    /// Mensajes descartados por el tope desde que arrancó la interfaz.
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Mensajes descartados por el tope que el filtro actual habría mostrado. La lista del chat lo compara entre
    /// dos actualizaciones para saber cuántas filas salieron por arriba.
    pub fn evicted_visible(&self) -> u64 {
        PLATFORMS
            .iter()
            .filter(|platform| self.filter.admits(**platform))
            .map(|platform| self.evicted_by[platform_slot(*platform)])
            .sum()
    }

    /// El mensaje número `index` entre los que deja pasar el filtro (0 es el más antiguo).
    pub fn visible_at(&self, index: usize) -> Option<&ChatLine> {
        match self.filter {
            ChatFilter::All => self.lines.get(index),
            ChatFilter::Only(_) => self.visible().nth(index),
        }
    }

    /// Los mensajes que deja pasar el filtro, del más antiguo al más nuevo.
    pub fn visible(&self) -> impl DoubleEndedIterator<Item = &ChatLine> {
        self.lines
            .iter()
            .filter(|line| self.filter.admits(line.platform))
    }

    /// Cuántos mensajes deja pasar el filtro.
    pub fn visible_len(&self) -> usize {
        self.visible().count()
    }

    /// Guarda cómo salió el último envío.
    pub fn set_last_send(&mut self, reports: Vec<ChatSendReport>) {
        self.last_send = reports;
    }

    /// Cómo salió el último envío, una entrada por plataforma.
    pub fn last_send(&self) -> &[ChatSendReport] {
        &self.last_send
    }
}

/// Estado del inicio de sesión de una plataforma.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LoginState {
    /// No se ha pedido o ya terminó sin novedad que mostrar.
    #[default]
    Idle,
    /// Se está dejando lista la sesión; todavía no hace falta el navegador.
    Working,
    /// Hay que autorizar en el navegador con este enlace.
    WaitingBrowser {
        /// Enlace de autorización.
        url: String,
    },
    /// La sesión quedó lista.
    Done(LoginOutcome),
    /// No se pudo; el texto dice por qué, sin tokens.
    Failed(String),
}

/// Cómo fue el arranque de una plataforma activada en los ajustes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StartState {
    /// Todavía no se pidió arrancarla.
    #[default]
    NotStarted,
    /// Está en marcha; lleva las limitaciones que la persona debe saber.
    Started {
        /// Avisos del engine, en español.
        warnings: Vec<String>,
    },
    /// No arrancó; el texto dice por qué.
    Failed(String),
}

/// Una plataforma en la pantalla de conexiones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformConnection {
    /// Plataforma.
    pub platform: Platform,
    /// Estado de su conexión.
    pub status: ConnectionStatus,
    /// Estado de su inicio de sesión.
    pub login: LoginState,
    /// Cómo fue su arranque.
    pub start: StartState,
}

/// Estado de las conexiones de Kick y de Twitch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionsModel {
    entries: Vec<PlatformConnection>,
}

impl Default for ConnectionsModel {
    fn default() -> Self {
        let entries = PLATFORMS
            .map(|platform| PlatformConnection {
                platform,
                status: ConnectionStatus::Disconnected,
                login: LoginState::Idle,
                start: StartState::NotStarted,
            })
            .to_vec();
        Self { entries }
    }
}

impl ConnectionsModel {
    /// Las dos plataformas, en el orden de [`PLATFORMS`].
    pub fn entries(&self) -> &[PlatformConnection] {
        &self.entries
    }

    /// La entrada de `platform`.
    pub fn get(&self, platform: Platform) -> Option<&PlatformConnection> {
        self.entries.iter().find(|entry| entry.platform == platform)
    }

    /// Aplica el estado que informa el engine; una plataforma que no informa queda desconectada.
    pub fn set_statuses(&mut self, statuses: &[(Platform, ConnectionStatus)]) {
        for entry in &mut self.entries {
            entry.status = statuses
                .iter()
                .find(|(platform, _)| *platform == entry.platform)
                .map_or(ConnectionStatus::Disconnected, |(_, status)| *status);
        }
    }

    /// Cambia el estado del inicio de sesión de `platform`.
    pub fn set_login(&mut self, platform: Platform, login: LoginState) {
        if let Some(entry) = self.entry_mut(platform) {
            entry.login = login;
        }
    }

    /// Anota cómo fue el arranque de `platform`.
    pub fn set_start(&mut self, platform: Platform, start: StartState) {
        if let Some(entry) = self.entry_mut(platform) {
            entry.start = start;
        }
    }

    fn entry_mut(&mut self, platform: Platform) -> Option<&mut PlatformConnection> {
        self.entries
            .iter_mut()
            .find(|entry| entry.platform == platform)
    }
}

/// Los ajustes tal como los ve la pantalla de ajustes.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsModel {
    /// Ajustes activos en el engine.
    pub settings: Settings,
    /// Secciones inválidas que el engine descartó al recargar.
    pub warnings: Vec<String>,
    /// Por qué falló la última recarga, si falló; los ajustes activos se conservan.
    pub reload_error: Option<String>,
}

impl SettingsModel {
    /// Crea el modelo con los ajustes con los que arrancó el engine.
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            warnings: Vec::new(),
            reload_error: None,
        }
    }
}

/// Qué se sabe de las recompensas ya creadas en una plataforma.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CatalogState {
    /// No se ha pedido.
    #[default]
    Idle,
    /// Se está consultando.
    Loading,
    /// La lista que dio la plataforma.
    Loaded(Vec<PlatformReward>),
    /// La plataforma no la dio; el texto dice por qué.
    Failed(String),
}

/// Lo que pasó con un canje, para la actividad de las recompensas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewardActivity {
    /// Plataforma del canje.
    pub platform: Platform,
    /// Título de la recompensa.
    pub title: String,
    /// Qué hizo SYON, en español.
    pub result: String,
}

/// Qué se sabe de las asociaciones recompensa → medio guardadas en `rewards.sqlite3`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum MappingsState {
    /// Todavía no se leyeron.
    #[default]
    Idle,
    /// Las asociaciones válidas, en el orden del almacén, y un aviso por cada una que se descartó.
    Loaded {
        /// Asociaciones válidas.
        mappings: Vec<RewardMapping>,
        /// Qué asociaciones se descartaron y por qué.
        warnings: Vec<String>,
    },
    /// No se pudieron leer; el texto dice por qué.
    Failed(String),
}

/// Un destino de webhook tal como lo dibuja la interfaz. No lleva la dirección ni el secreto: de la dirección solo se
/// ve el host, igual que en el registro y en `syon webhooks list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookRow {
    /// Identificador estable del destino.
    pub id: String,
    /// Nombre que le puso la persona.
    pub name: String,
    /// Host de la dirección, en minúsculas y sin puerto.
    pub host: String,
    /// `true` si la dirección usa `https`.
    pub https: bool,
    /// Formato de la carga.
    pub format: WebhookFormat,
    /// Eventos que recibe, en el orden del tipo.
    pub events: Vec<WebhookEventType>,
    /// Orígenes de los que recibe eventos, en el orden del tipo.
    pub platforms: Vec<WebhookPlatform>,
    /// `true` si las cargas se firman con un secreto.
    pub signed: bool,
    /// Interruptor del destino.
    pub enabled: bool,
}

impl From<&WebhookEndpoint> for WebhookRow {
    fn from(endpoint: &WebhookEndpoint) -> Self {
        Self {
            id: endpoint.id.clone(),
            name: endpoint.name.clone(),
            host: endpoint.url.host().to_owned(),
            https: endpoint.url.is_https(),
            format: endpoint.format,
            events: endpoint.events.iter().copied().collect(),
            platforms: endpoint.platforms.iter().copied().collect(),
            signed: endpoint.secret.is_some(),
            enabled: endpoint.enabled,
        }
    }
}

/// Lo que se sabe de `webhooks.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WebhooksState {
    /// Todavía no se leyó.
    #[default]
    Idle,
    /// Los destinos guardados, en el orden del archivo.
    Loaded(Vec<WebhookRow>),
    /// No se pudo leer; el texto dice por qué.
    Failed(String),
}

/// Cómo va el envío de prueba a un destino.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookTestState {
    /// Se está enviando.
    Sending,
    /// Terminó; el informe dice cómo respondió el destino.
    Done(WebhookTestReport),
}

/// Webhooks salientes: los destinos, el último error de un cambio y el resultado de la última prueba de cada uno.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WebhooksModel {
    state: WebhooksState,
    /// Por qué falló el último cambio (alta, baja o interruptor).
    error: Option<String>,
    tests: HashMap<String, WebhookTestState>,
}

impl WebhooksModel {
    /// Los destinos leídos.
    pub fn state(&self) -> &WebhooksState {
        &self.state
    }

    /// Cambia los destinos leídos. Una lectura nueva borra el error del último cambio y las pruebas de destinos que ya
    /// no existen.
    pub fn set_state(&mut self, state: WebhooksState) {
        if let WebhooksState::Loaded(rows) = &state {
            self.tests
                .retain(|id, _| rows.iter().any(|row| &row.id == id));
        }
        self.state = state;
        self.error = None;
    }

    /// Por qué falló el último cambio, si falló.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Anota por qué falló un cambio.
    pub fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }

    /// Cómo va la última prueba del destino `id`, si se probó.
    pub fn test(&self, id: &str) -> Option<&WebhookTestState> {
        self.tests.get(id)
    }

    /// Anota cómo va la prueba del destino `id`.
    pub fn set_test(&mut self, id: String, state: WebhookTestState) {
        self.tests.insert(id, state);
    }
}

/// Recompensas: las asociaciones, el catálogo de cada plataforma y los canjes recientes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RewardsModel {
    mappings: MappingsState,
    /// Por qué falló el último cambio de una asociación (alta, edición o baja).
    error: Option<String>,
    catalogs: [CatalogState; 2],
    activity: VecDeque<RewardActivity>,
}

impl RewardsModel {
    /// Las asociaciones guardadas.
    pub fn mappings(&self) -> &MappingsState {
        &self.mappings
    }

    /// Cambia las asociaciones leídas. Una lectura nueva borra el error del último cambio: ya no describe lo que se ve.
    pub fn set_mappings(&mut self, mappings: MappingsState) {
        self.mappings = mappings;
        self.error = None;
    }

    /// Por qué falló el último cambio de una asociación, si falló.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Anota por qué falló un cambio de asociación.
    pub fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }

    /// Catálogo de `platform`.
    pub fn catalog(&self, platform: Platform) -> &CatalogState {
        &self.catalogs[slot(platform)]
    }

    /// Cambia el catálogo de `platform`.
    pub fn set_catalog(&mut self, platform: Platform, state: CatalogState) {
        self.catalogs[slot(platform)] = state;
    }

    /// Añade un canje a la actividad; con el tope, se descarta el más antiguo.
    pub fn push_activity(&mut self, activity: RewardActivity) {
        if self.activity.len() == ACTIVITY_CAPACITY {
            self.activity.pop_front();
        }
        self.activity.push_back(activity);
    }

    /// Canjes recientes, del más antiguo al más nuevo.
    pub fn activity(&self) -> impl DoubleEndedIterator<Item = &RewardActivity> {
        self.activity.iter()
    }
}

/// Posición de una plataforma en los arreglos de dos casillas.
fn slot(platform: Platform) -> usize {
    match platform {
        Platform::Kick => 0,
        Platform::Twitch => 1,
    }
}

/// La música: lo que suena y el estado del reproductor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicModel {
    /// `false` si `[music] enabled` está apagado: no hay manejador y el resto no vale.
    pub available: bool,
    /// La pista que suena y si está en pausa.
    pub now_playing: Option<NowPlayingInfo>,
    /// Pistas que esperan, sin contar la que suena, en el orden en que sonarán.
    pub queue: Vec<QueueEntry>,
    /// Volumen, de 0 a 100.
    pub volume: u8,
    /// Por qué no sonó la última pista que falló, si falló.
    pub failure: Option<String>,
}

/// Una playlist abierta: su nombre y sus pistas, en orden.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistContents {
    /// Nombre de la playlist.
    pub name: String,
    /// Sus pistas.
    pub tracks: Vec<Track>,
}

/// Lo que se sabe de las playlists guardadas.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicLibraryData {
    /// Las playlists, con cuántas pistas tiene cada una.
    pub playlists: Vec<PlaylistSummary>,
    /// La playlist abierta, si hay una y existe.
    pub selected: Option<PlaylistContents>,
    /// Por qué no se pudieron leer, si falló.
    pub error: Option<String>,
    /// `true` cuando ya se leyeron al menos una vez.
    pub loaded: bool,
}

/// Cómo salió la última orden de música que pidió la persona.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusicFeedback {
    /// `true` si salió bien.
    pub ok: bool,
    /// Qué pasó, en una línea.
    pub text: String,
}

/// Las playlists y el aviso de la última orden de la pantalla de música.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicLibrary {
    data: MusicLibraryData,
    feedback: Option<MusicFeedback>,
}

impl MusicLibrary {
    /// Las playlists leídas.
    pub fn data(&self) -> &MusicLibraryData {
        &self.data
    }

    /// El aviso de la última orden, si hay uno.
    pub fn feedback(&self) -> Option<&MusicFeedback> {
        self.feedback.as_ref()
    }

    /// Cambia las playlists leídas.
    pub fn set_data(&mut self, data: MusicLibraryData) {
        self.data = MusicLibraryData {
            loaded: true,
            ..data
        };
    }

    /// Anota cómo salió la última orden.
    pub fn set_feedback(&mut self, feedback: MusicFeedback) {
        self.feedback = Some(feedback);
    }
}

/// Las voces de la pantalla de voz, lo que se está descargando y el último error.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VoicesModel {
    /// Las voces del modelo y las descargables; vacío hasta que el puente las lee.
    pub entries: Vec<VoiceEntry>,
    /// Si el modelo de voz está instalado.
    pub model_installed: bool,
    /// Voces que se están descargando.
    pub downloading: Vec<u32>,
    /// Por qué falló la última orden.
    pub error: Option<String>,
}

/// Las pistas recientes y las más oídas, para las listas de la pantalla de música.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicHistoryData {
    /// Las últimas pistas que sonaron, sin repetir, la más reciente primero.
    pub recent: Vec<Track>,
    /// Las que más veces sonaron, de más a menos.
    pub top: Vec<TopTrack>,
    /// `true` cuando ya se leyeron al menos una vez.
    pub loaded: bool,
}

/// Carátulas de las pistas que la pantalla de música ha pedido. Usa los mismos estados que los emotes: se pide una
/// vez por sesión y una carátula que falló no se vuelve a pedir.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoversModel {
    images: HashMap<VideoId, EmoteImageState>,
}

impl CoversModel {
    /// Archivo de la carátula de `id`, si ya está lista.
    pub fn path(&self, id: &VideoId) -> Option<&Path> {
        match self.images.get(id) {
            Some(EmoteImageState::Ready(path)) => Some(path),
            _ => None,
        }
    }

    /// Marca como `Loading` las pistas de `wanted` con miniatura que aún no se han pedido y las devuelve, sin
    /// repetidas, para que quien llama las pida al engine.
    pub fn request(&mut self, wanted: impl IntoIterator<Item = Track>) -> Vec<Track> {
        let mut to_fetch = Vec::new();
        for track in wanted {
            if track.thumbnail.is_some() && !self.images.contains_key(&track.id) {
                self.images
                    .insert(track.id.clone(), EmoteImageState::Loading);
                to_fetch.push(track);
            }
        }
        to_fetch
    }

    /// Anota el resultado de pedir la carátula de `id`. `true` si cambió algo.
    pub fn set(&mut self, id: VideoId, state: EmoteImageState) -> bool {
        self.images.insert(id, state.clone()) != Some(state)
    }
}

/// Los overlays: dónde escucha el servidor y las direcciones de sus páginas.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct OverlaysModel {
    /// Valor de `[overlay] enabled`.
    pub enabled: bool,
    /// Dirección en la que escucha el servidor, si está en marcha.
    pub addr: Option<SocketAddr>,
    /// Pantallas conectadas ahora mismo.
    pub connections: usize,
    /// Páginas con su dirección, que lleva el token.
    pub pages: Vec<OverlayPage>,
}

impl fmt::Debug for OverlaysModel {
    // A mano: las direcciones de las páginas llevan el token y no deben acabar en un registro.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OverlaysModel")
            .field("enabled", &self.enabled)
            .field("addr", &self.addr)
            .field("connections", &self.connections)
            .field(
                "pages",
                &format_args!("{} (direcciones ocultas)", self.pages.len()),
            )
            .finish()
    }
}

/// Carga del bus y de la propia interfaz: lo que la barra de estado enseña como «eventos perdidos».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BusLoad {
    /// Eventos que el bus descartó porque la cola de la interfaz estaba llena.
    pub dropped_by_bus: u64,
    /// Eventos que el puente descartó porque la interfaz no los recogía.
    pub dropped_by_bridge: u64,
    /// Eventos que esperan en la cola del bus.
    pub queued: usize,
}

impl BusLoad {
    /// Total de eventos que la interfaz no llegó a ver.
    pub fn lost(&self) -> u64 {
        self.dropped_by_bus + self.dropped_by_bridge
    }
}

/// Estado de la imagen de un emote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmoteImageState {
    /// Se pidió al engine y todavía no llegó.
    Loading,
    /// Está en la caché, en este archivo.
    Ready(PathBuf),
    /// No se pudo obtener; el texto explica por qué. No se vuelve a pedir en esta sesión.
    Failed(String),
}

/// Imágenes de los emotes que el chat ha pedido.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmoteImagesModel {
    images: HashMap<EmoteImage, EmoteImageState>,
}

impl EmoteImagesModel {
    /// Estado de `emote`; `None` si nadie lo ha pedido.
    pub fn state(&self, emote: &EmoteImage) -> Option<&EmoteImageState> {
        self.images.get(emote)
    }

    /// Archivo de la imagen de `emote`, si ya está lista.
    pub fn path(&self, emote: &EmoteImage) -> Option<&Path> {
        match self.images.get(emote) {
            Some(EmoteImageState::Ready(path)) => Some(path),
            _ => None,
        }
    }

    /// Marca como `Loading` los emotes de `wanted` que aún no se han pedido y los devuelve, sin repetidos, para que
    /// quien llama los pida al engine. Los que ya están cargando, listos o fallidos no vuelven a pedirse.
    pub fn request(&mut self, wanted: impl IntoIterator<Item = EmoteImage>) -> Vec<EmoteImage> {
        let mut to_fetch = Vec::new();
        for emote in wanted {
            if !self.images.contains_key(&emote) {
                self.images.insert(emote.clone(), EmoteImageState::Loading);
                to_fetch.push(emote);
            }
        }
        to_fetch
    }

    /// Anota el resultado de pedir `emote`. `true` si cambió algo.
    pub fn set(&mut self, emote: EmoteImage, state: EmoteImageState) -> bool {
        self.images.insert(emote, state.clone()) != Some(state)
    }
}

/// La imagen de un avatar tal como la dio la plataforma, sin decodificar. Los bytes van en un `Arc` para que copiar el
/// mensaje del puente al modelo no copie la imagen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvatarImage {
    /// Formato de la imagen.
    pub format: AvatarFormat,
    /// Bytes de la imagen.
    pub bytes: Arc<[u8]>,
}

/// Estado del avatar de un usuario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvatarState {
    /// Se pidió al engine y todavía no llegó.
    Loading,
    /// Ya está.
    Ready(AvatarImage),
    /// No hay avatar (el usuario no tiene, o no se pudo obtener). No se vuelve a pedir en esta sesión: el engine ya
    /// reintenta por su cuenta.
    Missing,
}

/// Avatares de los usuarios que el chat ha pedido.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AvatarsModel {
    avatars: HashMap<AvatarKey, AvatarState>,
}

impl AvatarsModel {
    /// Estado del avatar de `key`; `None` si nadie lo ha pedido.
    pub fn state(&self, key: &AvatarKey) -> Option<&AvatarState> {
        self.avatars.get(key)
    }

    /// Imagen del avatar de `key`, si ya está lista.
    pub fn image(&self, key: &AvatarKey) -> Option<&AvatarImage> {
        match self.avatars.get(key) {
            Some(AvatarState::Ready(image)) => Some(image),
            _ => None,
        }
    }

    /// Marca como `Loading` a los usuarios de `wanted` que aún no se han pedido y los devuelve, sin repetidos, para
    /// que quien llama los pida al engine.
    pub fn request(&mut self, wanted: impl IntoIterator<Item = AvatarKey>) -> Vec<AvatarKey> {
        let mut to_fetch = Vec::new();
        for key in wanted {
            if !self.avatars.contains_key(&key) {
                self.avatars.insert(key.clone(), AvatarState::Loading);
                to_fetch.push(key);
            }
        }
        to_fetch
    }

    /// Anota el resultado de pedir `key`: `Some` si llegó una imagen y `None` si no hay. `true` si cambió algo.
    pub fn set(&mut self, key: AvatarKey, image: Option<AvatarImage>) -> bool {
        let state = image.map_or(AvatarState::Missing, AvatarState::Ready);
        self.avatars.insert(key, state.clone()) != Some(state)
    }
}

/// Tope de participantes distintos que se cuentan en una sesión.
const MAX_CHATTERS: usize = 10_000;

/// Contadores de lo visto en el chat desde que se abrió la aplicación.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionStats {
    messages: [u64; PLATFORMS.len()],
    chatters: HashMap<(Platform, String), u64>,
    commands: HashMap<String, u64>,
}

impl SessionStats {
    /// Cuenta un mensaje del chat; lo que escribe el propio bot no cuenta.
    fn record(&mut self, event: &Event, chat: &ChatSettings) {
        let EventKind::Chat(message) = &event.kind else {
            return;
        };
        if message.is_self == Some(true) {
            return;
        }
        self.messages[platform_slot(event.platform)] += 1;
        let key = (event.platform, message.author.name.clone());
        if self.chatters.len() < MAX_CHATTERS || self.chatters.contains_key(&key) {
            *self.chatters.entry(key).or_default() += 1;
        }
        let Some(word) = message
            .text
            .strip_prefix(&chat.prefix)
            .and_then(|rest| rest.split_whitespace().next())
        else {
            return;
        };
        let used = chat.commands.iter().find(|command| {
            command.enabled
                && std::iter::once(&command.name)
                    .chain(&command.aliases)
                    .any(|name| name.eq_ignore_ascii_case(word))
        });
        if let Some(command) = used {
            *self.commands.entry(command.name.clone()).or_default() += 1;
        }
    }

    /// Mensajes recibidos de `platform`.
    pub fn messages(&self, platform: Platform) -> u64 {
        self.messages[platform_slot(platform)]
    }

    /// Mensajes recibidos de todas las plataformas.
    pub fn total_messages(&self) -> u64 {
        self.messages.iter().sum()
    }

    /// Personas distintas que escribieron.
    pub fn participants(&self) -> usize {
        self.chatters.len()
    }

    /// Veces que alguien pidió un comando.
    pub fn command_uses(&self) -> u64 {
        self.commands.values().sum()
    }

    /// Quienes más escribieron, de más a menos.
    pub fn top_chatters(&self, limit: usize) -> Vec<(Platform, &str, u64)> {
        let mut top: Vec<_> = self
            .chatters
            .iter()
            .map(|((platform, name), count)| (*platform, name.as_str(), *count))
            .collect();
        top.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(b.1)));
        top.truncate(limit);
        top
    }

    /// Comandos más pedidos, de más a menos.
    pub fn top_commands(&self, limit: usize) -> Vec<(&str, u64)> {
        let mut top: Vec<_> = self
            .commands
            .iter()
            .map(|(name, count)| (name.as_str(), *count))
            .collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        top.truncate(limit);
        top
    }
}

/// Todo lo que dibujan las vistas.
#[derive(Debug, Clone, PartialEq)]
pub struct UiState {
    /// Chat unificado.
    pub chat: ChatModel,
    /// Contadores de la sesión.
    pub session: SessionStats,
    /// Conexiones e inicios de sesión.
    pub connections: ConnectionsModel,
    /// Ajustes.
    pub settings: SettingsModel,
    /// Recompensas.
    pub rewards: RewardsModel,
    /// Destinos de webhooks salientes.
    pub webhooks: WebhooksModel,
    /// Música.
    pub music: MusicModel,
    /// Playlists y aviso de la última orden de música.
    pub music_library: MusicLibrary,
    /// Pistas recientes y ranking de la música.
    pub music_history: MusicHistoryData,
    /// Las voces de la síntesis.
    pub voices: VoicesModel,
    /// Carátulas de la música.
    pub covers: CoversModel,
    /// Overlays.
    pub overlays: OverlaysModel,
    /// Eventos perdidos.
    pub bus: BusLoad,
    /// Imágenes de los emotes del chat.
    pub images: EmoteImagesModel,
    /// Avatares de los usuarios del chat.
    pub avatars: AvatarsModel,
    /// Avisos de eventos que la ventana aún no mostró.
    pub toasts: ToastQueue,
}

impl UiState {
    /// Estado inicial con los ajustes con los que arrancó el engine.
    pub fn new(settings: Settings) -> Self {
        Self {
            chat: ChatModel::new(CHAT_CAPACITY),
            session: SessionStats::default(),
            connections: ConnectionsModel::default(),
            settings: SettingsModel::new(settings),
            rewards: RewardsModel::default(),
            webhooks: WebhooksModel::default(),
            music: MusicModel::default(),
            music_library: MusicLibrary::default(),
            music_history: MusicHistoryData::default(),
            voices: VoicesModel::default(),
            covers: CoversModel::default(),
            overlays: OverlaysModel::default(),
            bus: BusLoad::default(),
            images: EmoteImagesModel::default(),
            avatars: AvatarsModel::default(),
            toasts: ToastQueue::default(),
        }
    }

    /// Aplica un mensaje del puente. Devuelve `true` si algo cambió y hay que volver a dibujar.
    pub fn apply(&mut self, message: UiMessage) -> bool {
        match message {
            UiMessage::Event(event) => self.apply_event(&event),
            UiMessage::Bus(load) => replace(&mut self.bus, load),
            UiMessage::Connections(statuses) => {
                let connected = ConnectionStatus::Connected;
                let newly_connected: Vec<Platform> = statuses
                    .iter()
                    .filter(|&&(platform, status)| {
                        status == connected
                            && self
                                .connections
                                .get(platform)
                                .is_some_and(|entry| entry.status != connected)
                    })
                    .map(|&(platform, _)| platform)
                    .collect();
                let before = self.connections.clone();
                self.connections.set_statuses(&statuses);
                self.toasts.push_all(
                    newly_connected
                        .into_iter()
                        .map(|platform| Toast::PlatformConnected { platform }),
                );
                self.connections != before
            }
            UiMessage::Login { platform, state } => {
                self.connections.set_login(platform, state);
                true
            }
            UiMessage::Started { platform, state } => {
                self.connections.set_start(platform, state);
                true
            }
            UiMessage::RewardCatalog { platform, state } => {
                self.rewards.set_catalog(platform, state);
                true
            }
            UiMessage::RewardMappings(state) => {
                // Solo se compara una lista leída con otra: la primera lectura no es un cambio.
                let toasts = match (self.rewards.mappings(), &state) {
                    (
                        MappingsState::Loaded {
                            mappings: before, ..
                        },
                        MappingsState::Loaded {
                            mappings: after, ..
                        },
                    ) => mapping_changes(before, after),
                    _ => Vec::new(),
                };
                self.toasts.push_all(toasts);
                self.rewards.set_mappings(state);
                true
            }
            UiMessage::RewardMappingFailed(reason) => {
                self.rewards.set_error(reason);
                true
            }
            UiMessage::Webhooks(state) => {
                self.webhooks.set_state(state);
                true
            }
            UiMessage::WebhookFailed(reason) => {
                self.webhooks.set_error(reason);
                true
            }
            UiMessage::WebhookTest { id, state } => {
                self.webhooks.set_test(id, state);
                true
            }
            UiMessage::RewardActivity(activity) => {
                self.rewards.push_activity(activity);
                true
            }
            UiMessage::EmoteImage { emote, state } => self.images.set(emote, state),
            UiMessage::Avatar { key, image } => self.avatars.set(key, image),
            UiMessage::SettingsReloaded { settings, warnings } => {
                let toasts = command_changes(
                    &self.settings.settings.chat.commands,
                    &settings.chat.commands,
                );
                self.toasts.push_all(toasts);
                self.settings = SettingsModel {
                    settings: *settings,
                    warnings,
                    reload_error: None,
                };
                true
            }
            UiMessage::SettingsFailed(reason) => {
                self.settings.reload_error = Some(reason);
                true
            }
            UiMessage::Music(music) => replace(&mut self.music, music),
            UiMessage::MusicLibrary(data) => {
                self.music_library.set_data(data);
                true
            }
            UiMessage::MusicHistory(data) => replace(
                &mut self.music_history,
                MusicHistoryData {
                    loaded: true,
                    ..data
                },
            ),
            UiMessage::Cover { id, state } => self.covers.set(id, state),
            UiMessage::Voices {
                entries,
                model_installed,
            } => {
                self.voices.entries = entries;
                self.voices.model_installed = model_installed;
                true
            }
            UiMessage::VoiceDownloading(voice) => {
                self.voices.downloading.push(voice);
                self.voices.error = None;
                true
            }
            UiMessage::VoiceDownloaded(voice) => {
                self.voices.downloading.retain(|id| *id != voice);
                true
            }
            UiMessage::VoiceError(error) => replace(&mut self.voices.error, error),
            UiMessage::MusicFeedback(feedback) => {
                self.music_library.set_feedback(feedback);
                true
            }
            UiMessage::Overlays(overlays) => replace(&mut self.overlays, overlays),
            UiMessage::ChatSent(reports) => {
                self.chat.set_last_send(reports);
                true
            }
        }
    }

    /// Aplica un evento al chat y, si merece un aviso, lo deja en la cola. Un aviso nuevo cuenta como cambio: la
    /// ventana se entera de que hay algo que mostrar por el redibujado.
    fn apply_event(&mut self, event: &Arc<Event>) -> bool {
        self.session.record(event, &self.settings.settings.chat);
        let chat_changed = self.chat.apply(event);
        match Toast::from_event(event) {
            Some(toast) => {
                self.toasts.push(toast);
                true
            }
            None => chat_changed,
        }
    }
}

/// Sustituye `slot` por `value` y dice si eran distintos.
fn replace<T: PartialEq>(slot: &mut T, value: T) -> bool {
    if *slot == value {
        false
    } else {
        *slot = value;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toasts::Change;
    use syon_app::{ChatCommand, RewardDisplay, RewardKey};
    use syon_domain::{ChatMessage, User};

    fn chat_event(platform: Platform, id: &str, text: &str) -> Event {
        Event {
            platform,
            received_at: Timestamp::from_unix_ms(1),
            kind: EventKind::Chat(ChatMessage {
                id: MessageId::new(id),
                author: User::new("ana"),
                author_id: None,
                roles: ChatRoles::default(),
                is_self: None,
                text: text.to_owned(),
                emotes: Vec::new(),
                color: Some("#ff0000".to_owned()),
            }),
        }
    }

    fn deleted_event(platform: Platform, id: &str) -> Event {
        Event {
            platform,
            received_at: Timestamp::from_unix_ms(2),
            kind: EventKind::ChatMessageDeleted {
                id: MessageId::new(id),
            },
        }
    }

    #[test]
    fn evicted_visible_cuenta_solo_lo_que_el_filtro_mostraba() {
        let mut chat = ChatModel::new(2);
        chat.apply(&chat_event(Platform::Kick, "a", "uno"));
        chat.apply(&chat_event(Platform::Twitch, "b", "dos"));
        // Entran dos más: salen la de Kick y la de Twitch.
        chat.apply(&chat_event(Platform::Twitch, "c", "tres"));
        chat.apply(&chat_event(Platform::Twitch, "d", "cuatro"));
        assert_eq!(chat.evicted(), 2);
        assert_eq!(chat.evicted_visible(), 2, "con todas, salen las dos");
        chat.set_filter(ChatFilter::Only(Platform::Kick));
        assert_eq!(chat.evicted_visible(), 1);
        chat.set_filter(ChatFilter::Only(Platform::Twitch));
        assert_eq!(chat.evicted_visible(), 1);
    }

    #[test]
    fn count_for_cuenta_los_mensajes_de_cada_plataforma_sin_mirar_el_filtro() {
        let mut chat = ChatModel::new(10);
        chat.apply(&chat_event(Platform::Kick, "a", "uno"));
        chat.apply(&chat_event(Platform::Twitch, "b", "dos"));
        chat.apply(&chat_event(Platform::Kick, "c", "tres"));
        chat.set_filter(ChatFilter::Only(Platform::Twitch));
        assert_eq!(chat.count_for(Platform::Kick), 2);
        assert_eq!(chat.count_for(Platform::Twitch), 1);
    }

    #[test]
    fn visible_at_numera_los_mensajes_que_deja_pasar_el_filtro() {
        let mut chat = ChatModel::new(10);
        chat.apply(&chat_event(Platform::Kick, "a", "uno"));
        chat.apply(&chat_event(Platform::Twitch, "b", "dos"));
        chat.apply(&chat_event(Platform::Kick, "c", "tres"));
        assert_eq!(chat.visible_at(1).unwrap().id.as_str(), "b");
        assert!(chat.visible_at(3).is_none());
        chat.set_filter(ChatFilter::Only(Platform::Kick));
        assert_eq!(chat.visible_at(1).unwrap().id.as_str(), "c");
        assert!(chat.visible_at(2).is_none());
    }

    #[test]
    fn el_chat_descarta_los_mas_antiguos_al_llegar_al_tope_y_los_cuenta() {
        let mut chat = ChatModel::new(3);
        for n in 0..5 {
            assert!(chat.apply(&chat_event(Platform::Kick, &n.to_string(), "hola")));
        }
        assert_eq!(chat.len(), 3);
        assert_eq!(chat.evicted(), 2);
        let ids: Vec<_> = chat.visible().map(|line| line.id.as_str()).collect();
        assert_eq!(ids, ["2", "3", "4"]);
    }

    #[test]
    fn un_tope_de_cero_se_trata_como_uno() {
        let mut chat = ChatModel::new(0);
        chat.apply(&chat_event(Platform::Kick, "a", "uno"));
        chat.apply(&chat_event(Platform::Kick, "b", "dos"));
        assert_eq!(chat.len(), 1);
        assert_eq!(chat.visible().next().unwrap().id.as_str(), "b");
    }

    #[test]
    fn el_filtro_deja_pasar_solo_la_plataforma_elegida() {
        let mut chat = ChatModel::new(10);
        chat.apply(&chat_event(Platform::Kick, "k", "de kick"));
        chat.apply(&chat_event(Platform::Twitch, "t", "de twitch"));
        assert_eq!(chat.visible_len(), 2);
        chat.set_filter(ChatFilter::Only(Platform::Twitch));
        assert_eq!(chat.visible_len(), 1);
        assert_eq!(chat.visible().next().unwrap().text, "de twitch");
        assert_eq!(chat.len(), 2, "el filtro no borra nada");
    }

    #[test]
    fn un_borrado_marca_el_mensaje_de_su_plataforma_y_no_el_de_otra_con_el_mismo_id() {
        let mut chat = ChatModel::new(10);
        chat.apply(&chat_event(Platform::Kick, "x", "kick"));
        chat.apply(&chat_event(Platform::Twitch, "x", "twitch"));
        assert!(chat.apply(&deleted_event(Platform::Twitch, "x")));
        let flags: Vec<_> = chat.visible().map(|line| line.deleted).collect();
        assert_eq!(flags, [false, true]);
        assert!(
            !chat.apply(&deleted_event(Platform::Twitch, "x")),
            "ya estaba"
        );
        assert!(!chat.apply(&deleted_event(Platform::Kick, "no-existe")));
    }

    #[test]
    fn un_evento_que_no_es_de_chat_no_cambia_el_chat() {
        let mut chat = ChatModel::new(10);
        let event = Event {
            platform: Platform::Kick,
            received_at: Timestamp::from_unix_ms(0),
            kind: EventKind::StreamEnded,
        };
        assert!(!chat.apply(&event));
        assert!(chat.is_empty());
    }

    #[test]
    fn las_conexiones_empiezan_desconectadas_en_el_orden_de_la_interfaz() {
        let connections = ConnectionsModel::default();
        let order: Vec<_> = connections.entries().iter().map(|e| e.platform).collect();
        assert_eq!(order, PLATFORMS);
        assert!(
            connections
                .entries()
                .iter()
                .all(|e| e.status == ConnectionStatus::Disconnected)
        );
    }

    #[test]
    fn una_plataforma_que_el_engine_no_informa_queda_desconectada() {
        let mut connections = ConnectionsModel::default();
        connections.set_statuses(&[(Platform::Kick, ConnectionStatus::Connected)]);
        assert_eq!(
            connections.get(Platform::Kick).unwrap().status,
            ConnectionStatus::Connected
        );
        connections.set_statuses(&[(Platform::Twitch, ConnectionStatus::Connecting)]);
        assert_eq!(
            connections.get(Platform::Kick).unwrap().status,
            ConnectionStatus::Disconnected
        );
        assert_eq!(
            connections.get(Platform::Twitch).unwrap().status,
            ConnectionStatus::Connecting
        );
    }

    #[test]
    fn la_actividad_de_recompensas_tiene_tope() {
        let mut rewards = RewardsModel::default();
        for n in 0..ACTIVITY_CAPACITY + 5 {
            rewards.push_activity(RewardActivity {
                platform: Platform::Kick,
                title: n.to_string(),
                result: "alerta".to_owned(),
            });
        }
        assert_eq!(rewards.activity().count(), ACTIVITY_CAPACITY);
        assert_eq!(rewards.activity().next().unwrap().title, "5");
    }

    #[test]
    fn el_catalogo_de_cada_plataforma_es_independiente() {
        let mut rewards = RewardsModel::default();
        rewards.set_catalog(Platform::Twitch, CatalogState::Loading);
        assert_eq!(rewards.catalog(Platform::Kick), &CatalogState::Idle);
        assert_eq!(rewards.catalog(Platform::Twitch), &CatalogState::Loading);
    }

    #[test]
    fn el_debug_de_los_overlays_no_imprime_el_token() {
        let overlays = OverlaysModel {
            enabled: true,
            addr: None,
            connections: 0,
            pages: vec![OverlayPage {
                route: "chat".to_owned(),
                url: "http://127.0.0.1:1/chat?token=SECRETO".to_owned(),
            }],
        };
        let text = format!("{overlays:?}");
        assert!(!text.contains("SECRETO"), "{text}");
        assert!(!format!("{:?}", UiState::new(Settings::default()).overlays).contains("token"));
    }

    #[test]
    fn apply_dice_si_hay_que_volver_a_dibujar() {
        let mut state = UiState::new(Settings::default());
        let load = BusLoad {
            dropped_by_bus: 2,
            dropped_by_bridge: 1,
            queued: 0,
        };
        assert!(state.apply(UiMessage::Bus(load)));
        assert!(!state.apply(UiMessage::Bus(load)), "igual que antes");
        assert_eq!(state.bus.lost(), 3);
        assert!(state.apply(UiMessage::Event(Arc::new(chat_event(
            Platform::Kick,
            "a",
            "hola"
        )))));
        assert!(!state.apply(UiMessage::Event(Arc::new(Event {
            platform: Platform::Kick,
            received_at: Timestamp::from_unix_ms(0),
            kind: EventKind::PollDeleted,
        }))));
    }

    #[test]
    fn conectar_una_plataforma_deja_un_aviso_solo_la_primera_vez() {
        let mut state = UiState::new(Settings::default());
        let connected = vec![(Platform::Kick, ConnectionStatus::Connected)];
        state.apply(UiMessage::Connections(connected.clone()));
        assert_eq!(
            state.toasts.take(),
            [Toast::PlatformConnected {
                platform: Platform::Kick
            }]
        );
        // El mismo estado otra vez no es una conexión nueva.
        state.apply(UiMessage::Connections(connected));
        assert!(state.toasts.is_empty());
        // Desconectar no avisa; volver a conectar sí.
        state.apply(UiMessage::Connections(Vec::new()));
        assert!(state.toasts.is_empty());
        state.apply(UiMessage::Connections(vec![(
            Platform::Kick,
            ConnectionStatus::Connected,
        )]));
        assert_eq!(state.toasts.take().len(), 1);
    }

    #[test]
    fn recargar_los_ajustes_avisa_de_los_comandos_que_cambian() {
        let mut state = UiState::new(Settings::default());
        let mut settings = Settings::default();
        settings.chat.commands.push(ChatCommand {
            name: "!hola".to_owned(),
            aliases: Vec::new(),
            response: "hola".to_owned(),
            enabled: true,
            platforms: Vec::new(),
            allowed_roles: Vec::new(),
            pattern: None,
            cooldown_seconds: 5,
        });
        let reload = |settings: &Settings| UiMessage::SettingsReloaded {
            settings: Box::new(settings.clone()),
            warnings: Vec::new(),
        };
        state.apply(reload(&settings));
        assert_eq!(state.toasts.take().len(), 1, "creado");
        state.apply(reload(&settings));
        assert!(state.toasts.is_empty(), "sin cambios no hay aviso");
        settings.chat.commands[0].enabled = false;
        state.apply(reload(&settings));
        assert_eq!(
            state.toasts.take(),
            [Toast::CommandChanged {
                name: "!hola".to_owned(),
                change: Change::Disabled
            }]
        );
    }

    #[test]
    fn la_primera_lectura_de_las_asociaciones_no_avisa() {
        let mut state = UiState::new(Settings::default());
        let loaded = |titles: &[&str]| {
            UiMessage::RewardMappings(MappingsState::Loaded {
                mappings: titles
                    .iter()
                    .map(|title| {
                        let key = RewardKey::new(Platform::Kick, title).expect("título válido");
                        RewardMapping::new(key, "a.png".into(), RewardDisplay::default())
                            .expect("asociación válida")
                    })
                    .collect(),
                warnings: Vec::new(),
            })
        };
        state.apply(loaded(&["Uno"]));
        assert!(state.toasts.is_empty());
        state.apply(loaded(&["Uno", "Dos"]));
        assert_eq!(state.toasts.take().len(), 1);
        state.apply(loaded(&["Dos"]));
        assert_eq!(state.toasts.take().len(), 1);
    }

    #[test]
    fn un_evento_del_canal_deja_un_aviso_y_el_chat_no() {
        let mut state = UiState::new(Settings::default());
        assert!(state.apply(UiMessage::Event(Arc::new(chat_event(
            Platform::Kick,
            "a",
            "hola"
        )))));
        assert!(state.toasts.is_empty(), "el chat no avisa");
        let followed = Event {
            platform: Platform::Twitch,
            received_at: Timestamp::from_unix_ms(2),
            kind: EventKind::Followed {
                user: User::new("ana"),
            },
        };
        assert!(state.apply(UiMessage::Event(Arc::new(followed))));
        assert_eq!(
            state.toasts.take(),
            [Toast::Followed {
                platform: Platform::Twitch,
                user: "ana".to_owned()
            }]
        );
        assert!(state.toasts.is_empty());
    }

    #[test]
    fn recargar_los_ajustes_guarda_los_avisos_y_un_fallo_conserva_los_activos() {
        let mut state = UiState::new(Settings::default());
        state.apply(UiMessage::SettingsReloaded {
            settings: Box::default(),
            warnings: vec!["[tts] inválida".to_owned()],
        });
        assert_eq!(state.settings.warnings, ["[tts] inválida"]);
        state.apply(UiMessage::SettingsFailed("sintaxis".to_owned()));
        assert_eq!(state.settings.reload_error.as_deref(), Some("sintaxis"));
        assert_eq!(
            state.settings.warnings.len(),
            1,
            "los ajustes activos se conservan"
        );
    }

    #[test]
    fn una_lectura_nueva_de_asociaciones_borra_el_error_del_ultimo_cambio() {
        let mut rewards = RewardsModel::default();
        assert_eq!(rewards.mappings(), &MappingsState::Idle);
        rewards.set_error("no se pudo guardar".to_owned());
        assert_eq!(rewards.error(), Some("no se pudo guardar"));
        rewards.set_mappings(MappingsState::Loaded {
            mappings: Vec::new(),
            warnings: vec!["una descartada".to_owned()],
        });
        assert_eq!(rewards.error(), None);
        assert!(
            matches!(rewards.mappings(), MappingsState::Loaded { warnings, .. } if warnings.len() == 1)
        );
    }

    fn user(platform: Platform, id: &str) -> AvatarKey {
        AvatarKey::new(platform, id).expect("identificador válido")
    }

    fn image(byte: u8) -> AvatarImage {
        AvatarImage {
            format: AvatarFormat::Png,
            bytes: Arc::from([byte, byte].as_slice()),
        }
    }

    #[test]
    fn los_avatares_se_piden_una_sola_vez_y_guardan_su_resultado() {
        let mut avatars = AvatarsModel::default();
        let kick = user(Platform::Kick, "7");
        let twitch = user(Platform::Twitch, "7");
        assert_eq!(avatars.state(&kick), None);

        let first = avatars.request([kick.clone(), kick.clone(), twitch.clone()]);
        assert_eq!(first, [kick.clone(), twitch.clone()]);
        assert_eq!(avatars.state(&kick), Some(&AvatarState::Loading));
        assert_eq!(avatars.image(&kick), None);
        assert!(avatars.request([kick.clone(), twitch.clone()]).is_empty());

        assert!(avatars.set(kick.clone(), Some(image(1))));
        assert_eq!(avatars.image(&kick), Some(&image(1)));
        assert!(!avatars.set(kick.clone(), Some(image(1))), "sin cambios");
        assert!(avatars.set(twitch.clone(), None));
        assert_eq!(avatars.state(&twitch), Some(&AvatarState::Missing));
        assert_eq!(avatars.image(&twitch), None);
        assert!(
            avatars.request([twitch]).is_empty(),
            "un usuario sin avatar no se vuelve a pedir"
        );
    }

    #[test]
    fn un_mensaje_de_avatar_se_aplica_al_estado() {
        let mut state = UiState::new(Settings::default());
        let key = user(Platform::Kick, "9");
        let changed = state.apply(UiMessage::Avatar {
            key: key.clone(),
            image: Some(image(3)),
        });
        assert!(changed);
        assert_eq!(state.avatars.image(&key), Some(&image(3)));
    }

    fn emote(id: &str) -> EmoteImage {
        EmoteImage::new(Platform::Twitch, id).expect("identificador válido")
    }

    #[test]
    fn pedir_un_emote_nuevo_lo_deja_cargando_y_no_se_repite() {
        let mut images = EmoteImagesModel::default();
        assert_eq!(images.state(&emote("25")), None);

        let first = images.request([emote("25"), emote("25"), emote("7")]);
        assert_eq!(first, [emote("25"), emote("7")]);
        assert_eq!(images.state(&emote("25")), Some(&EmoteImageState::Loading));
        assert_eq!(images.path(&emote("25")), None);

        assert!(images.request([emote("25"), emote("7")]).is_empty());
    }

    #[test]
    fn un_emote_listo_da_su_ruta_y_uno_fallido_no_se_vuelve_a_pedir() {
        let mut images = EmoteImagesModel::default();
        images.request([emote("25"), emote("7")]);

        assert!(images.set(emote("25"), EmoteImageState::Ready(PathBuf::from("25.png"))));
        assert!(images.set(emote("7"), EmoteImageState::Failed("404".to_owned())));

        assert_eq!(images.path(&emote("25")), Some(Path::new("25.png")));
        assert_eq!(images.path(&emote("7")), None);
        assert!(images.request([emote("25"), emote("7")]).is_empty());
    }

    #[test]
    fn repetir_el_mismo_resultado_no_cuenta_como_cambio() {
        let mut images = EmoteImagesModel::default();
        let ready = EmoteImageState::Ready(PathBuf::from("25.png"));
        assert!(images.set(emote("25"), ready.clone()));
        assert!(!images.set(emote("25"), ready));
    }

    #[test]
    fn el_mensaje_de_la_imagen_llega_al_modelo() {
        let mut state = UiState::new(Settings::default());
        state.images.request([emote("25")]);

        let changed = state.apply(UiMessage::EmoteImage {
            emote: emote("25"),
            state: EmoteImageState::Ready(PathBuf::from("25.png")),
        });

        assert!(changed);
        assert_eq!(state.images.path(&emote("25")), Some(Path::new("25.png")));
    }

    #[test]
    fn las_caratulas_se_piden_una_vez_y_solo_si_la_pista_tiene_miniatura() {
        let track = |id: &str, thumbnail: Option<&str>| Track {
            id: VideoId::parse(id).unwrap(),
            title: "t".to_owned(),
            artist: "a".to_owned(),
            duration: std::time::Duration::from_secs(1),
            thumbnail: thumbnail.map(str::to_owned),
        };
        let mut covers = CoversModel::default();
        let con = track("AAAAAAAAAAA", Some("https://i.ytimg.com/a.jpg"));
        let sin = track("BBBBBBBBBBB", None);

        let first = covers.request([con.clone(), sin.clone(), con.clone()]);
        let again = covers.request([con.clone()]);

        assert_eq!(first, vec![con.clone()]);
        assert!(again.is_empty());
        assert!(covers.path(&con.id).is_none());
        assert!(covers.set(
            con.id.clone(),
            EmoteImageState::Ready(PathBuf::from("a.jpg"))
        ));
        assert_eq!(covers.path(&con.id), Some(Path::new("a.jpg")));
        assert!(covers.request([sin]).is_empty());
    }

    #[test]
    fn la_biblioteca_de_musica_guarda_playlists_y_el_ultimo_aviso() {
        let mut state = UiState::new(Settings::default());
        assert!(!state.music_library.data().loaded);
        let data = MusicLibraryData {
            playlists: vec![PlaylistSummary {
                name: "rock".to_owned(),
                tracks: 2,
            }],
            ..MusicLibraryData::default()
        };
        state.apply(UiMessage::MusicLibrary(data));
        assert!(state.music_library.data().loaded);
        assert_eq!(state.music_library.data().playlists.len(), 1);
        state.apply(UiMessage::MusicFeedback(MusicFeedback {
            ok: false,
            text: "no".to_owned(),
        }));
        assert_eq!(state.music_library.feedback().map(|f| f.ok), Some(false));
    }
}
