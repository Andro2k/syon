//! Puente entre el engine y la interfaz ([diseño 016](../../../docs/designs/016-interfaz-gpui-kit.md), sección 4).
//!
//! El engine y GPUI viven en ejecutores distintos y se hablan solo por canales; nada aquí espera al otro lado:
//!
//! ```text
//! bus del engine ──(cola acotada)──▶ hilo del puente ──(canal)──▶ UiReceiver ──▶ modelos
//!                                         │                           ▲
//!   órdenes de la UI ──▶ hilos propios ───┴──── UiSender + Wake ───────┘
//! ```
//!
//! - El puente es un consumidor más del bus: si la interfaz va lenta, **pierde sus propios eventos y los cuenta**
//!   ([`BusLoad`]); nunca frena a las plataformas.
//! - Despertar al hilo de dibujo va detrás de [`Wake`]. [`Signal`] es la implementación real y no usa GPUI, así que
//!   todo lo de este archivo se prueba sin abrir una ventana.
//! - Todo lo que toca GPUI está en [`gpui_point`], el único punto que habría que cambiar si el spike (P72) elige un
//!   respaldo del ADR-0005.
//! - Las órdenes largas (iniciar sesión, arrancar plataformas, enviar chat) corren en hilos propios: `Engine::login`
//!   y `ChatHandle::send` bloquean y fallan si se llaman desde una tarea asíncrona o desde el hilo de dibujo.

use crate::i18n::t;
use crate::models::{
    AvatarImage, BusLoad, CatalogState, ChatSendReport, EmoteImageState, LoginState, MappingsState,
    MusicFeedback, MusicHistoryData, MusicLibraryData, MusicModel, OverlaysModel, PlaylistContents,
    RewardActivity, StartState, WebhookRow, WebhookTestState, WebhooksState,
};
use crate::webhook_admin::{self, NewWebhook, WebhookAdminError};
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, TryLockError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Waker},
    thread::{self, JoinHandle},
    time::Duration,
};
use syon_app::{
    AdminError, AvatarKey, ChatCommand, ChatSettings, ConnectionStatus, EmoteImage, MappingEdit,
    NewMapping, NewReward, OverlaySettings, RewardStore, Settings, Track, UiSettings, VideoId,
    VoiceEntry, WebhookEndpointStore,
};
use syon_domain::{Event, EventKind, Platform};
use syon_engine::{
    AppCredentials, BlockingMusic, Engine, LoginError, LoginOutcome, MusicHandle, OverlayPage,
    PlatformCredentials, PlatformStart, PlaylistError, RewardOutcome, new_webhook_endpoint_id,
    overlay_urls,
};

/// Pistas recientes que lee la pantalla de música.
const RECENT_TRACKS: usize = 6;
/// Pistas del ranking que lee la pantalla de música.
const TOP_TRACKS: usize = 5;

/// Nombre con el que el puente se suscribe al bus; aparece en `EventBus::stats` y en el registro.
pub const CONSUMER_NAME: &str = "ui";
/// Eventos que caben en la cola del bus para el puente.
pub const BUS_QUEUE: usize = 1_024;
/// Eventos que pueden esperar en el canal hacia la interfaz antes de descartarse.
pub const UI_EVENT_QUEUE: usize = 2_048;
/// Cada cuánto mira el puente si hay eventos nuevos en el bus.
const PUMP_INTERVAL: Duration = Duration::from_millis(10);
/// Cada cuánto el puente lee el estado que el engine no anuncia por el bus (conexiones, música, overlays).
const TICK_INTERVAL: Duration = Duration::from_millis(250);

/// Despierta al hilo de dibujo cuando hay mensajes nuevos. Se llama desde cualquier hilo y no debe esperar.
pub trait Wake: Send + Sync + 'static {
    /// Avisa de que hay algo que recoger en el [`UiReceiver`].
    fn wake(&self);
}

/// Estado interno de [`Signal`].
#[derive(Default)]
struct SignalState {
    raised: bool,
    waiter: Option<Waker>,
}

/// Aviso de un solo uso que se puede esperar con `await`: la implementación real de [`Wake`].
///
/// Un aviso que llega antes de empezar a esperar no se pierde, y varios seguidos valen por uno: quien espera
/// vacía el canal entero cada vez que despierta.
#[derive(Default)]
pub struct Signal {
    state: Mutex<SignalState>,
}

impl Signal {
    /// Crea un aviso sin levantar.
    pub fn new() -> Self {
        Self::default()
    }

    /// Futuro que se completa cuando alguien llama a [`Wake::wake`] (o ya lo había hecho) y baja el aviso.
    pub fn notified(&self) -> Notified<'_> {
        Notified { signal: self }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, SignalState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Wake for Signal {
    fn wake(&self) {
        // El `Waker` se llama con el cerrojo ya soltado.
        let waiter = {
            let mut state = self.state();
            state.raised = true;
            state.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }
}

/// Futuro de [`Signal::notified`].
pub struct Notified<'a> {
    signal: &'a Signal,
}

impl Future for Notified<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.signal.state();
        if state.raised {
            state.raised = false;
            Poll::Ready(())
        } else {
            state.waiter = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Lo que el puente entrega a la interfaz. Los modelos lo aplican con `UiState::apply`.
#[derive(Debug)]
pub enum UiMessage {
    /// Un evento del bus.
    Event(Arc<Event>),
    /// La cola del bus y los eventos perdidos.
    Bus(BusLoad),
    /// Estado de la conexión de cada plataforma registrada.
    Connections(Vec<(Platform, ConnectionStatus)>),
    /// Avance del inicio de sesión de una plataforma.
    Login {
        /// Plataforma.
        platform: Platform,
        /// Nuevo estado.
        state: LoginState,
    },
    /// Resultado de arrancar una plataforma.
    Started {
        /// Plataforma.
        platform: Platform,
        /// Cómo salió.
        state: StartState,
    },
    /// Catálogo de recompensas de una plataforma.
    RewardCatalog {
        /// Plataforma.
        platform: Platform,
        /// Nuevo estado.
        state: CatalogState,
    },
    /// Las asociaciones recompensa → medio que hay guardadas ahora.
    RewardMappings(MappingsState),
    /// Un alta, edición o baja de asociación no se pudo hacer; el texto dice por qué.
    RewardMappingFailed(String),
    /// Las pistas recientes y el ranking de la música.
    MusicHistory(MusicHistoryData),
    /// La carátula de una pista llegó (o no se pudo conseguir).
    Cover {
        /// Pista de la carátula.
        id: VideoId,
        /// Estado nuevo.
        state: EmoteImageState,
    },
    /// Las playlists guardadas y la que está abierta.
    MusicLibrary(MusicLibraryData),
    /// Cómo salió la última orden de música.
    MusicFeedback(MusicFeedback),
    /// Las voces que hay y si el modelo está instalado.
    Voices {
        /// Las del modelo y las descargables.
        entries: Vec<VoiceEntry>,
        /// Si el modelo de voz está instalado.
        model_installed: bool,
    },
    /// Empezó la descarga de una voz.
    VoiceDownloading(u32),
    /// Terminó la descarga de una voz, bien o mal.
    VoiceDownloaded(u32),
    /// El error de la última orden de voz, o `None` si salió bien.
    VoiceError(Option<String>),
    /// Los destinos de webhooks que hay guardados ahora.
    Webhooks(WebhooksState),
    /// Un alta, baja o interruptor de un destino no se pudo hacer; el texto dice por qué.
    WebhookFailed(String),
    /// Cómo va el envío de prueba a un destino.
    WebhookTest {
        /// Identificador del destino.
        id: String,
        /// Nuevo estado.
        state: WebhookTestState,
    },
    /// Qué hizo SYON con un canje.
    RewardActivity(RewardActivity),
    /// Llegó la imagen de un emote, o falló.
    EmoteImage {
        /// Emote pedido.
        emote: EmoteImage,
        /// Cómo salió.
        state: EmoteImageState,
    },
    /// Llegó el avatar de un usuario del chat, o no hay.
    Avatar {
        /// Usuario pedido.
        key: AvatarKey,
        /// La imagen, o `None` si no tiene o no se pudo obtener.
        image: Option<AvatarImage>,
    },
    /// Los ajustes se recargaron.
    SettingsReloaded {
        /// Ajustes ya activos (en una caja: son grandes y el resto de mensajes no).
        settings: Box<Settings>,
        /// Secciones inválidas que se descartaron.
        warnings: Vec<String>,
    },
    /// La recarga de ajustes falló; siguen los anteriores.
    SettingsFailed(String),
    /// Estado de la música.
    Music(MusicModel),
    /// Estado de los overlays.
    Overlays(OverlaysModel),
    /// Resultado de un envío de chat.
    ChatSent(Vec<ChatSendReport>),
}

/// Lo que comparten los dos extremos del canal.
struct Shared {
    /// Eventos del bus que aún no recogió la interfaz.
    pending_events: AtomicUsize,
    event_capacity: usize,
    /// Eventos descartados porque la interfaz no los recogía.
    dropped_events: AtomicU64,
}

/// Qué pasó al entregar un evento a la interfaz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Quedó en el canal.
    Delivered,
    /// El canal de eventos estaba lleno y se descartó, contado.
    Dropped,
    /// La interfaz ya no escucha.
    Disconnected,
}

/// Extremo del canal que usan el engine y los hilos del puente. Es barato de clonar.
#[derive(Clone)]
pub struct UiSender {
    tx: mpsc::Sender<UiMessage>,
    shared: Arc<Shared>,
    wake: Arc<dyn Wake>,
}

/// Extremo del canal que lee el hilo de dibujo.
pub struct UiReceiver {
    rx: mpsc::Receiver<UiMessage>,
    shared: Arc<Shared>,
}

/// Crea el canal hacia la interfaz. Los eventos del bus tienen una cola acotada de `event_capacity` (mínimo 1) y se
/// descartan y cuentan al llenarse; el resto de mensajes (resultados de órdenes, estado) nunca se descartan porque
/// son pocos y la persona espera verlos. Cada mensaje entregado llama a `wake`.
pub fn channel(event_capacity: usize, wake: Arc<dyn Wake>) -> (UiSender, UiReceiver) {
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(Shared {
        pending_events: AtomicUsize::new(0),
        event_capacity: event_capacity.max(1),
        dropped_events: AtomicU64::new(0),
    });
    let sender = UiSender {
        tx,
        shared: Arc::clone(&shared),
        wake,
    };
    (sender, UiReceiver { rx, shared })
}

impl UiSender {
    /// Entrega un mensaje que no es un evento del bus y despierta a la interfaz. `false` si ya no escucha.
    pub fn send(&self, message: UiMessage) -> bool {
        if self.tx.send(message).is_err() {
            return false;
        }
        self.wake.wake();
        true
    }

    /// Entrega un evento del bus sin esperar: con el canal lleno lo descarta y lo cuenta.
    pub fn send_event(&self, event: Arc<Event>) -> Delivery {
        if self.shared.pending_events.load(Ordering::Acquire) >= self.shared.event_capacity {
            self.shared.dropped_events.fetch_add(1, Ordering::Relaxed);
            return Delivery::Dropped;
        }
        self.shared.pending_events.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(UiMessage::Event(event)).is_err() {
            self.shared.pending_events.fetch_sub(1, Ordering::AcqRel);
            return Delivery::Disconnected;
        }
        self.wake.wake();
        Delivery::Delivered
    }

    /// Eventos descartados desde que se creó el canal.
    pub fn dropped_events(&self) -> u64 {
        self.shared.dropped_events.load(Ordering::Relaxed)
    }
}

impl UiReceiver {
    /// Saca el siguiente mensaje si hay alguno, sin esperar.
    pub fn try_recv(&self) -> Option<UiMessage> {
        let message = self.rx.try_recv().ok()?;
        if matches!(message, UiMessage::Event(_)) {
            self.shared.pending_events.fetch_sub(1, Ordering::AcqRel);
        }
        Some(message)
    }

    /// Saca todos los mensajes que hay ahora, del más antiguo al más nuevo.
    pub fn drain(&self) -> Vec<UiMessage> {
        std::iter::from_fn(|| self.try_recv()).collect()
    }
}

/// Qué devuelve la fuente de eventos que lee el hilo del puente.
#[derive(Debug)]
pub enum SourcePoll {
    /// Hay un evento.
    Event(Arc<Event>),
    /// No hay nada ahora.
    Empty,
    /// La fuente se cerró: no llegarán más.
    Closed,
}

/// Lanza el hilo que pasa los eventos de la fuente (la cola del bus) al canal de la interfaz. Termina cuando se
/// levanta `stop`, cuando la fuente se cierra o cuando la interfaz deja de escuchar.
pub fn spawn_pump(
    mut poll: impl FnMut() -> SourcePoll + Send + 'static,
    sender: UiSender,
    stop: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("syon-ui-bus".to_owned())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                match poll() {
                    SourcePoll::Event(event) => {
                        if sender.send_event(event) == Delivery::Disconnected {
                            break;
                        }
                    }
                    SourcePoll::Empty => thread::park_timeout(PUMP_INTERVAL),
                    SourcePoll::Closed => break,
                }
            }
        })
}

/// Lanza un hilo que llama a `tick` cada `interval` hasta que se levanta `stop`.
pub fn spawn_ticker(
    name: &str,
    interval: Duration,
    mut tick: impl FnMut() + Send + 'static,
    stop: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name(name.to_owned()).spawn(move || {
        while !stop.load(Ordering::Acquire) {
            tick();
            thread::park_timeout(interval);
        }
    })
}

/// Lanza el inicio de sesión en un hilo propio: `Engine::login` bloquea y falla si se llama desde una tarea
/// asíncrona, y desde el hilo de dibujo congelaría la ventana. `work` recibe el emisor para anunciar el enlace del
/// navegador. Avisa `Working` al empezar y `Done` o `Failed` al terminar; si ni siquiera se puede crear el hilo,
/// avisa `Failed` y devuelve el error.
pub fn spawn_login(
    sender: &UiSender,
    platform: Platform,
    work: impl FnOnce(&UiSender) -> Result<LoginOutcome, LoginError> + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    let thread_sender = sender.clone();
    let spawned = thread::Builder::new()
        .name(format!("syon-ui-login-{platform:?}").to_lowercase())
        .spawn(move || {
            thread_sender.send(UiMessage::Login {
                platform,
                state: LoginState::Working,
            });
            let state = match work(&thread_sender) {
                Ok(outcome) => LoginState::Done(outcome),
                Err(error) => LoginState::Failed(error.to_string()),
            };
            thread_sender.send(UiMessage::Login { platform, state });
        });
    if let Err(error) = &spawned {
        sender.send(UiMessage::Login {
            platform,
            state: LoginState::Failed(t!("bridge-login-thread-failed", error = error.to_string())),
        });
    }
    spawned
}

/// Cómo quedó el arranque de una plataforma, para la pantalla.
fn start_state(start: &PlatformStart) -> StartState {
    match &start.outcome {
        Ok(()) => StartState::Started {
            warnings: start.warnings.iter().map(ToString::to_string).collect(),
        },
        Err(error) => StartState::Failed(error.to_string()),
    }
}

/// El mensaje que cuenta cómo salió guardar los ajustes: los ajustes recargados o el motivo del fallo.
fn reloaded_message(saved: Result<Vec<String>, String>, engine: &Engine) -> UiMessage {
    match saved {
        Ok(warnings) => UiMessage::SettingsReloaded {
            settings: Box::new(engine.settings().clone()),
            warnings,
        },
        Err(reason) => UiMessage::SettingsFailed(reason),
    }
}

/// Recuerda el último valor enviado para no repetir mensajes (y despertares) cuando nada cambió.
struct Latest<T>(Option<T>);

impl<T: PartialEq + Clone> Latest<T> {
    fn new() -> Self {
        Self(None)
    }

    /// `true` si `value` es distinto del último que se anotó; en ese caso lo anota.
    fn changed(&mut self, value: &T) -> bool {
        if self.0.as_ref() == Some(value) {
            false
        } else {
            self.0 = Some(value.clone());
            true
        }
    }
}

/// Último estado enviado de lo que el engine no anuncia por el bus.
struct Snapshots {
    connections: Latest<Vec<(Platform, ConnectionStatus)>>,
    music: Latest<MusicModel>,
    overlays: Latest<OverlaysModel>,
    bus: Latest<BusLoad>,
}

/// Texto del resultado de un canje para la actividad de recompensas; `None` si el evento no era un canje.
fn describe_outcome(outcome: &RewardOutcome) -> Option<String> {
    Some(match outcome {
        RewardOutcome::Ignored => return None,
        RewardOutcome::BlankTitle => t!("bridge-reward-blank-title"),
        RewardOutcome::NoMapping => t!("bridge-reward-no-mapping"),
        RewardOutcome::MissingFile(path) => t!(
            "bridge-reward-missing-file",
            path = path.display().to_string()
        ),
        RewardOutcome::Shown => t!("bridge-reward-shown"),
        RewardOutcome::OverlayFailed(error) => {
            t!("bridge-reward-overlay-failed", error = error.to_string())
        }
    })
}

/// Manda las voces que hay ahora.
fn send_voices(engine: &SharedEngine, sender: &UiSender) {
    let guard = engine.read().unwrap_or_else(PoisonError::into_inner);
    let entries = guard.voices().entries();
    let model_installed = guard.tts_model_installed();
    drop(guard);
    sender.send(UiMessage::Voices {
        entries,
        model_installed,
    });
}

/// Toma el cerrojo de lectura del engine sin esperar; `None` si alguien lo tiene para escribir. Un cerrojo
/// envenenado se usa igual: el engine no deja datos a medias detrás de él.
fn try_read(engine: &RwLock<Engine>) -> Option<RwLockReadGuard<'_, Engine>> {
    match engine.try_read() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// El engine compartido con los hilos del puente y los hilos de las órdenes.
type SharedEngine = Arc<RwLock<Engine>>;

/// El puente con un engine ya arrancado: lo comparte con sus hilos y ofrece las órdenes que la interfaz le da.
///
/// Las órdenes no esperan: cada una corre en un hilo propio y su resultado vuelve por el canal como un
/// [`UiMessage`]. El engine va detrás de un `RwLock`: lo que lee (`login`, estado) toma el cerrojo compartido y lo
/// que cambia (`start_platforms`, `reload_settings`) el exclusivo, así que un inicio de sesión largo retrasa el
/// arranque de plataformas que se pida después, pero nunca a la interfaz.
pub struct EngineBridge {
    engine: SharedEngine,
    sender: UiSender,
    chat: syon_engine::ChatHandle,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl EngineBridge {
    /// Se suscribe al bus, fija el observador de recompensas y lanza los hilos del puente. Devuelve el puente, el
    /// extremo que lee la interfaz y los ajustes con los que arrancó el engine, para crear los modelos.
    pub fn start(engine: Engine, wake: Arc<dyn Wake>) -> io::Result<(Self, UiReceiver, Settings)> {
        let (sender, receiver) = channel(UI_EVENT_QUEUE, wake);
        let stop = Arc::new(AtomicBool::new(false));

        let mut events = engine.bus().subscribe(CONSUMER_NAME, BUS_QUEUE);
        engine.observe_rewards(reward_observer(sender.clone()));
        let settings = engine.settings().clone();
        let overlay_enabled = settings.overlay.enabled;
        // Un fallo al leer el token deja la lista vacía; la pantalla de overlays lo mostrará sin direcciones.
        let pages = overlay_urls(engine.paths()).map_or_else(|_| Vec::new(), |urls| urls.pages);
        let music = engine.music();
        let chat = engine.chat_handle();
        let engine: SharedEngine = Arc::new(RwLock::new(engine));

        let pump = spawn_pump(
            move || match events.try_recv() {
                Ok(event) => SourcePoll::Event(event),
                Err(_) if events.is_closed() => SourcePoll::Closed,
                Err(_) => SourcePoll::Empty,
            },
            sender.clone(),
            Arc::clone(&stop),
        )?;
        let mut workers = vec![pump];

        let mut snapshots = Snapshots {
            connections: Latest::new(),
            music: Latest::new(),
            overlays: Latest::new(),
            bus: Latest::new(),
        };
        let tick_engine = Arc::clone(&engine);
        let tick_sender = sender.clone();
        let ticker = spawn_ticker(
            "syon-ui-estado",
            TICK_INTERVAL,
            move || {
                tick(
                    &tick_engine,
                    music.as_ref(),
                    overlay_enabled,
                    &pages,
                    &tick_sender,
                    &mut snapshots,
                );
            },
            Arc::clone(&stop),
        );
        match ticker {
            Ok(ticker) => workers.push(ticker),
            Err(error) => {
                stop.store(true, Ordering::Release);
                join_all(workers);
                return Err(error);
            }
        }

        let bridge = Self {
            engine,
            sender,
            chat,
            stop,
            workers,
        };
        Ok((bridge, receiver, settings))
    }

    /// Inicia sesión en `platform` en un hilo propio. Avisa `Working`, `WaitingBrowser { url }` si hace falta
    /// autorizar en el navegador, y `Done` o `Failed` al terminar.
    pub fn login(&self, platform: Platform, credentials: AppCredentials) -> io::Result<()> {
        let engine = Arc::clone(&self.engine);
        spawn_login(&self.sender, platform, move |sender| {
            let guard = engine.read().unwrap_or_else(PoisonError::into_inner);
            guard.login(platform, &credentials, |url| {
                sender.send(UiMessage::Login {
                    platform,
                    state: LoginState::WaitingBrowser {
                        url: url.to_owned(),
                    },
                });
            })
        })
        .map(drop)
    }

    /// Si hay que volver a autorizar `platform`. `None` si el engine está ocupado y no se puede saber ahora.
    pub fn missing_permissions(&self, platform: Platform) -> Option<bool> {
        let engine = self.engine.try_read().ok()?;
        Some(engine.missing_permissions(platform))
    }

    /// Arranca las plataformas activadas en los ajustes, en un hilo propio, y avisa `Started` por cada una. Si Twitch
    /// necesita sesión nueva, avisa `Login { WaitingBrowser }` con el enlace y espera a que la persona autorice.
    pub fn start_platforms(&self, credentials: PlatformCredentials) -> io::Result<()> {
        self.spawn_task("arranque", move |engine, sender| {
            let mut guard = engine.write().unwrap_or_else(PoisonError::into_inner);
            let results = guard.start_platforms(&credentials, |platform, url| {
                sender.send(UiMessage::Login {
                    platform,
                    state: LoginState::WaitingBrowser {
                        url: url.to_owned(),
                    },
                });
            });
            drop(guard);
            for start in results {
                sender.send(UiMessage::Started {
                    platform: start.platform,
                    state: start_state(&start),
                });
            }
        })
    }

    /// Conecta solo `platform`, en un hilo propio (ADR-0045): guarda el canal si es Kick, deja lista la sesión (en
    /// Kick, con el navegador; en Twitch lo hace el propio arranque), arranca el conector y, solo si todo salió bien,
    /// guarda `enabled = true` para reconectar sola al abrir. Avisa `Login`, `Started` y `SettingsReloaded` o
    /// `SettingsFailed`. Si la persona no autoriza o algo falla, no se guarda nada.
    pub fn connect_platform(
        &self,
        platform: Platform,
        credentials: PlatformCredentials,
        channel: Option<String>,
    ) -> io::Result<()> {
        self.spawn_task("conexión", move |engine, sender| {
            let fail = |reason: String| {
                sender.send(UiMessage::Started {
                    platform,
                    state: StartState::Failed(reason),
                });
            };
            if platform == Platform::Kick
                && let Some(channel) = channel.as_deref()
            {
                let mut guard = engine.write().unwrap_or_else(PoisonError::into_inner);
                let enabled = guard.settings().kick.enabled;
                if let Err(reason) = guard.save_platform(platform, enabled, Some(channel)) {
                    drop(guard);
                    fail(reason);
                    return;
                }
            }
            if platform == Platform::Kick
                && let Some(app) = credentials.kick.as_ref()
            {
                sender.send(UiMessage::Login {
                    platform,
                    state: LoginState::Working,
                });
                let guard = engine.read().unwrap_or_else(PoisonError::into_inner);
                let login = guard.login(platform, app, |url| {
                    sender.send(UiMessage::Login {
                        platform,
                        state: LoginState::WaitingBrowser {
                            url: url.to_owned(),
                        },
                    });
                });
                drop(guard);
                match login {
                    Ok(outcome) => {
                        sender.send(UiMessage::Login {
                            platform,
                            state: LoginState::Done(outcome),
                        });
                    }
                    Err(error) => {
                        let reason = error.to_string();
                        sender.send(UiMessage::Login {
                            platform,
                            state: LoginState::Failed(reason.clone()),
                        });
                        fail(reason);
                        return;
                    }
                }
            }
            let mut guard = engine.write().unwrap_or_else(PoisonError::into_inner);
            if platform == Platform::Kick {
                let _ = guard.reload_settings();
            }
            let start = guard.start_platform(platform, &credentials, &|which, url| {
                sender.send(UiMessage::Login {
                    platform: which,
                    state: LoginState::WaitingBrowser {
                        url: url.to_owned(),
                    },
                });
            });
            let started = start.outcome.is_ok();
            let saved = started.then(|| guard.save_platform(platform, true, None));
            let reloaded = saved.map(|saved| reloaded_message(saved, &guard));
            drop(guard);
            sender.send(UiMessage::Started {
                platform,
                state: start_state(&start),
            });
            if let Some(message) = reloaded {
                sender.send(message);
            }
        })
    }

    /// Desconecta solo `platform`, en un hilo propio: detiene su conector, lo quita del registro y guarda
    /// `enabled = false`, para que no se reconecte sola al abrir (ADR-0045).
    pub fn disconnect_platform(&self, platform: Platform) -> io::Result<()> {
        self.spawn_task("desconexión", move |engine, sender| {
            let mut guard = engine.write().unwrap_or_else(PoisonError::into_inner);
            guard.stop_platform(platform);
            let saved = guard.save_platform(platform, false, None);
            let message = reloaded_message(saved, &guard);
            drop(guard);
            sender.send(UiMessage::Started {
                platform,
                state: StartState::NotStarted,
            });
            sender.send(UiMessage::Login {
                platform,
                state: LoginState::Idle,
            });
            sender.send(message);
        })
    }

    /// Pide detenerse a todas las plataformas, en un hilo propio (el cerrojo puede estar tomado por un inicio de
    /// sesión).
    pub fn stop_platforms(&self) -> io::Result<()> {
        self.spawn_task("parada", |engine, _| {
            engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .stop_platforms();
        })
    }

    /// Vuelve a leer `settings.toml` y avisa `SettingsReloaded` o `SettingsFailed`.
    pub fn reload_settings(&self) -> io::Result<()> {
        self.spawn_task("ajustes", |engine, sender| {
            let mut guard = engine.write().unwrap_or_else(PoisonError::into_inner);
            let message = match guard.reload_settings() {
                Ok(warnings) => UiMessage::SettingsReloaded {
                    settings: Box::new(guard.settings().clone()),
                    warnings,
                },
                Err(reason) => UiMessage::SettingsFailed(reason),
            };
            drop(guard);
            sender.send(message);
        })
    }

    /// Guarda los comandos de chat y avisa `SettingsReloaded` o `SettingsFailed`.
    pub fn save_commands(&self, commands: Vec<ChatCommand>) -> io::Result<()> {
        self.save_settings("comandos", |engine| engine.save_commands(commands))
    }

    /// Guarda las reglas generales del chat y avisa igual que [`Self::save_commands`].
    pub fn save_chat_rules(&self, rules: ChatSettings) -> io::Result<()> {
        self.save_settings("reglas", |engine| engine.save_chat_rules(rules))
    }

    /// Guarda las preferencias de la interfaz (`[ui]`) y avisa igual que [`Self::save_commands`].
    pub fn save_ui(&self, ui: UiSettings) -> io::Result<()> {
        self.save_settings("interfaz", |engine| engine.save_ui(ui))
    }

    /// Guarda la sección `[overlay]` (widgets y apariencia) y avisa igual que [`Self::save_commands`]. El servidor y los
    /// widgets la leen al arrancar: lo guardado se aplica al reiniciar SYON.
    pub fn save_overlay(&self, overlay: OverlaySettings) -> io::Result<()> {
        self.save_settings("overlays", |engine| engine.save_overlay(overlay))
    }

    fn save_settings(
        &self,
        name: &str,
        save: impl FnOnce(&mut Engine) -> Result<Vec<String>, String> + Send + 'static,
    ) -> io::Result<()> {
        self.spawn_task(name, move |engine, sender| {
            let mut guard = engine.write().unwrap_or_else(PoisonError::into_inner);
            let message = match save(&mut guard) {
                Ok(warnings) => UiMessage::SettingsReloaded {
                    settings: Box::new(guard.settings().clone()),
                    warnings,
                },
                Err(reason) => UiMessage::SettingsFailed(reason),
            };
            drop(guard);
            sender.send(message);
        })
    }

    /// Pide a `platform` sus recompensas ya creadas: avisa `Loading` y después `Loaded` o `Failed`.
    pub fn list_rewards(&self, platform: Platform) -> io::Result<()> {
        self.spawn_task("recompensas", move |engine, sender| {
            sender.send(UiMessage::RewardCatalog {
                platform,
                state: CatalogState::Loading,
            });
            let done_sender = sender.clone();
            engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .list_platform_rewards(platform, move |result| {
                    let state = match result {
                        Ok(rewards) => CatalogState::Loaded(rewards),
                        Err(error) => CatalogState::Failed(error.to_string()),
                    };
                    done_sender.send(UiMessage::RewardCatalog { platform, state });
                });
        })
    }

    /// Crea una recompensa en `platform`: avisa `Loading` y después la lista actualizada o el fallo.
    pub fn save_reward(
        &self,
        platform: Platform,
        id: Option<String>,
        reward: NewReward,
    ) -> io::Result<()> {
        self.spawn_task("crear recompensa", move |engine, sender| {
            sender.send(UiMessage::RewardCatalog {
                platform,
                state: CatalogState::Loading,
            });
            let done_sender = sender.clone();
            engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .save_platform_reward(platform, id, reward, move |result| {
                    let state = match result {
                        Ok(rewards) => CatalogState::Loaded(rewards),
                        Err(error) => CatalogState::Failed(error),
                    };
                    done_sender.send(UiMessage::RewardCatalog { platform, state });
                });
        })
    }

    /// Lee las asociaciones recompensa → medio de `rewards.sqlite3` y avisa `RewardMappings`.
    pub fn load_reward_mappings(&self) -> io::Result<()> {
        self.spawn_task("asociaciones", |engine, sender| {
            let store = engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .reward_store();
            sender.send(UiMessage::RewardMappings(read_mappings(store.as_ref())));
        })
    }

    /// Crea o sustituye la asociación de una recompensa. Avisa `RewardMappings` con la lista nueva o
    /// `RewardMappingFailed` con el motivo.
    pub fn add_reward_mapping(&self, new: NewMapping) -> io::Result<()> {
        self.change_mappings("asociacion-alta", move |store| {
            syon_app::add_mapping(store, new).map(drop)
        })
    }

    /// Cambia lo indicado de una asociación que existe. Avisa igual que [`Self::add_reward_mapping`].
    pub fn edit_reward_mapping(&self, edit: MappingEdit) -> io::Result<()> {
        self.change_mappings("asociacion-edicion", move |store| {
            syon_app::edit_mapping(store, edit).map(drop)
        })
    }

    /// Quita la asociación de una recompensa. Avisa igual que [`Self::add_reward_mapping`].
    pub fn remove_reward_mapping(&self, platform: Platform, title: String) -> io::Result<()> {
        self.change_mappings("asociacion-baja", move |store| {
            syon_app::remove_mapping(store, platform, &title).map(drop)
        })
    }

    /// Hace un cambio sobre las asociaciones en un hilo propio. Si sale bien, el servicio de recompensas aplica la
    /// lista nueva y la interfaz recibe la que quedó guardada; si no, recibe el motivo y no se guardó nada.
    fn change_mappings(
        &self,
        name: &str,
        change: impl FnOnce(&dyn RewardStore) -> Result<(), AdminError> + Send + 'static,
    ) -> io::Result<()> {
        self.spawn_task(name, move |engine, sender| {
            let guard = engine.read().unwrap_or_else(PoisonError::into_inner);
            let store = guard.reward_store();
            let message = match change(store.as_ref()) {
                Ok(()) => {
                    guard.reload_rewards();
                    UiMessage::RewardMappings(read_mappings(store.as_ref()))
                }
                Err(error) => UiMessage::RewardMappingFailed(error.to_string()),
            };
            drop(guard);
            sender.send(message);
        })
    }

    /// Pausa (`true`) o reanuda (`false`) la pista que suena.
    pub fn music_pause(&self, pause: bool) -> io::Result<()> {
        self.music_task("musica-pausa", move |music, _| {
            if pause {
                music.pause();
            } else {
                music.resume();
            }
        })
    }

    /// Salta la pista que suena.
    pub fn music_skip(&self) -> io::Result<()> {
        self.music_task("musica-saltar", |music, _| {
            music.skip();
        })
    }

    /// Cambia el volumen (0 a 100).
    pub fn music_set_volume(&self, volume: u8) -> io::Result<()> {
        self.music_task("musica-volumen", move |music, _| {
            music.set_volume(volume);
        })
    }

    /// Pide una pista por búsqueda o enlace, como pista del streamer. Avisa `MusicFeedback`.
    pub fn music_request(&self, text: String) -> io::Result<()> {
        self.music_task("musica-pedir", move |music, sender| {
            let feedback = match music.request_blocking(&text, None) {
                Ok(requested) => MusicFeedback {
                    ok: true,
                    text: t!(
                        "music-feedback-queued",
                        title = requested.track.title.as_str(),
                        position = requested.position
                    ),
                },
                Err(error) => MusicFeedback {
                    ok: false,
                    text: error.to_string(),
                },
            };
            sender.send(UiMessage::MusicFeedback(feedback));
        })
    }

    /// Lee las pistas recientes y el ranking y avisa `MusicHistory`.
    pub fn load_music_history(&self) -> io::Result<()> {
        self.music_task("musica-historial", |music, sender| {
            sender.send(UiMessage::MusicHistory(MusicHistoryData {
                recent: music.recent_tracks(RECENT_TRACKS),
                top: music.top_tracks(TOP_TRACKS),
                loaded: true,
            }));
        })
    }

    /// Pide al engine la carátula de cada pista de `tracks` (la lee de la caché o la baja de YouTube) y avisa `Cover`
    /// por cada una al terminar. Quien llama pide solo las que `CoversModel::request` devolvió, para no repetir.
    pub fn fetch_covers(&self, tracks: Vec<Track>) -> io::Result<()> {
        if tracks.is_empty() {
            return Ok(());
        }
        self.spawn_task("caratulas", move |engine, sender| {
            let engine = engine.read().unwrap_or_else(PoisonError::into_inner);
            for track in tracks {
                let Some(url) = track.thumbnail else {
                    continue;
                };
                let done_sender = sender.clone();
                let id = track.id.clone();
                engine.fetch_cover_image(track.id, url, move |result| {
                    let state = match result {
                        Ok(path) => EmoteImageState::Ready(path),
                        Err(error) => EmoteImageState::Failed(error.to_string()),
                    };
                    done_sender.send(UiMessage::Cover { id, state });
                });
            }
        })
    }

    /// Pone en la cola una pista que ya se conoce (de las recientes o del ranking), como pista del streamer. Avisa
    /// `MusicFeedback`.
    pub fn music_enqueue(&self, track: Track) -> io::Result<()> {
        self.music_task("musica-encolar", move |music, sender| {
            let feedback = match music.enqueue(track, None) {
                Ok(requested) => MusicFeedback {
                    ok: true,
                    text: t!(
                        "music-feedback-queued",
                        title = requested.track.title.as_str(),
                        position = requested.position
                    ),
                },
                Err(error) => MusicFeedback {
                    ok: false,
                    text: error.to_string(),
                },
            };
            sender.send(UiMessage::MusicFeedback(feedback));
        })
    }

    /// Lee las playlists y abre `selected`, si se da. Avisa `MusicLibrary`.
    pub fn load_music_library(&self, selected: Option<String>) -> io::Result<()> {
        self.music_task("musica-playlists", move |music, sender| {
            sender.send(UiMessage::MusicLibrary(read_library(music, selected)));
        })
    }

    /// Crea una playlist vacía y la abre.
    pub fn create_playlist(&self, name: String) -> io::Result<()> {
        self.playlist_task("musica-crear", Some(name.clone()), move |music| {
            music.create_playlist(&name)?;
            Ok(t!("music-feedback-created", name = name.as_str()))
        })
    }

    /// Borra una playlist.
    pub fn delete_playlist(&self, name: String) -> io::Result<()> {
        self.playlist_task("musica-borrar", None, move |music| {
            music.delete_playlist(&name)?;
            Ok(t!("music-feedback-deleted", name = name.as_str()))
        })
    }

    /// Añade a una playlist la pista que da una búsqueda o un enlace.
    pub fn add_to_playlist(&self, name: String, text: String) -> io::Result<()> {
        self.playlist_task("musica-añadir", Some(name.clone()), move |music| {
            let track = music.add_to_playlist_blocking(&name, &text)?;
            Ok(t!(
                "music-feedback-added",
                title = track.title.as_str(),
                name = name.as_str()
            ))
        })
    }

    /// Quita de una playlist la pista que está en `position` (desde 1).
    pub fn remove_from_playlist(&self, name: String, position: usize) -> io::Result<()> {
        self.playlist_task("musica-quitar", Some(name.clone()), move |music| {
            let track = music.remove_from_playlist(&name, position)?;
            Ok(t!(
                "music-feedback-removed",
                title = track.title.as_str(),
                name = name.as_str()
            ))
        })
    }

    /// Manda una playlist a la cola, al final o (`front`) delante de lo que espera.
    pub fn play_playlist(&self, name: String, front: bool) -> io::Result<()> {
        self.playlist_task("musica-reproducir", Some(name.clone()), move |music| {
            let played = music.play_playlist(&name, front)?;
            Ok(t!(
                "music-feedback-playlist-queued",
                name = name.as_str(),
                queued = played.queued,
                skipped = played.skipped
            ))
        })
    }

    /// Ejecuta `task` en un hilo propio con el manejador de música. Sin música activada avisa
    /// `MusicFeedback` y no ejecuta nada.
    fn music_task(
        &self,
        name: &str,
        task: impl FnOnce(&BlockingMusic, &UiSender) + Send + 'static,
    ) -> io::Result<()> {
        self.spawn_task(name, move |engine, sender| {
            let music = engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .music_blocking();
            match music {
                Some(music) => task(&music, sender),
                None => {
                    sender.send(UiMessage::MusicFeedback(MusicFeedback {
                        ok: false,
                        text: t!("music-feedback-disabled"),
                    }));
                }
            }
        })
    }

    /// Una orden sobre las playlists: avisa cómo salió y vuelve a leerlas, con `reopen` abierta si se da.
    fn playlist_task(
        &self,
        name: &str,
        reopen: Option<String>,
        task: impl FnOnce(&BlockingMusic) -> Result<String, PlaylistError> + Send + 'static,
    ) -> io::Result<()> {
        self.music_task(name, move |music, sender| {
            let feedback = match task(music) {
                Ok(text) => MusicFeedback { ok: true, text },
                Err(error) => MusicFeedback {
                    ok: false,
                    text: error.to_string(),
                },
            };
            sender.send(UiMessage::MusicFeedback(feedback));
            sender.send(UiMessage::MusicLibrary(read_library(music, reopen)));
        })
    }

    /// Lee las voces y avisa `Voices`.
    pub fn load_voices(&self) -> io::Result<()> {
        self.spawn_task("voces", |engine, sender| send_voices(engine, sender))
    }

    /// Descarga una voz en un hilo propio, sin retener el engine mientras tanto.
    pub fn download_voice(&self, voice: u32) -> io::Result<()> {
        self.spawn_task("voz-descarga", move |engine, sender| {
            let voices = engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .voices();
            sender.send(UiMessage::VoiceDownloading(voice));
            let result = voices.download_blocking(voice);
            send_voices(engine, sender);
            sender.send(UiMessage::VoiceDownloaded(voice));
            sender.send(UiMessage::VoiceError(result.err()));
        })
    }

    /// Borra una voz descargada.
    pub fn remove_voice(&self, voice: u32) -> io::Result<()> {
        self.spawn_task("voz-baja", move |engine, sender| {
            let voices = engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .voices();
            let result = voices.remove(voice);
            send_voices(engine, sender);
            sender.send(UiMessage::VoiceError(result.err()));
        })
    }

    /// Guarda la voz elegida y avisa igual que [`Self::save_commands`].
    pub fn save_voice(&self, voice: u32) -> io::Result<()> {
        self.save_settings("voz", move |engine| engine.save_voice(voice))
    }

    /// Lee `text` con la voz `voice`. La primera vez carga el modelo, así que puede tardar.
    pub fn preview_voice(&self, voice: u32, text: String) -> io::Result<()> {
        self.spawn_task("voz-prueba", move |engine, sender| {
            let result = engine
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .preview_voice(voice, &text);
            sender.send(UiMessage::VoiceError(result.err()));
        })
    }

    /// Corta lo que suene.
    pub fn stop_voice(&self) -> io::Result<()> {
        self.spawn_task("voz-detener", |engine, _| {
            engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .stop_voice();
        })
    }

    /// Lee los destinos de `webhooks.toml` y avisa `Webhooks`.
    pub fn load_webhooks(&self) -> io::Result<()> {
        self.spawn_task("webhooks", |engine, sender| {
            let store = engine
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .webhook_store();
            sender.send(UiMessage::Webhooks(read_webhooks(store.as_ref())));
        })
    }

    /// Añade un destino nuevo (activo). Si sale bien, el servicio de webhooks aplica la lista y la interfaz recibe la
    /// que quedó guardada (`Webhooks`); si no, recibe el motivo (`WebhookFailed`) y no se guardó nada.
    pub fn add_webhook(&self, new: NewWebhook) -> io::Result<()> {
        self.change_webhooks("webhook-alta", move |store| {
            webhook_admin::add(store, new, new_webhook_endpoint_id())
        })
    }

    /// Activa o desactiva un destino. Avisa igual que [`Self::add_webhook`].
    pub fn set_webhook_enabled(&self, id: String, enabled: bool) -> io::Result<()> {
        self.change_webhooks("webhook-interruptor", move |store| {
            webhook_admin::set_enabled(store, &id, enabled)
        })
    }

    /// Quita un destino. Avisa igual que [`Self::add_webhook`].
    pub fn remove_webhook(&self, id: String) -> io::Result<()> {
        self.change_webhooks("webhook-baja", move |store| {
            webhook_admin::remove(store, &id)
        })
    }

    /// Envía un evento de prueba al destino `id` en un hilo propio. Avisa `WebhookTest` con `Sending` al empezar y con
    /// `Done` al terminar, o `WebhookFailed` si el destino ya no existe.
    pub fn test_webhook(&self, id: String) -> io::Result<()> {
        self.spawn_task("webhook-prueba", move |engine, sender| {
            let guard = engine.read().unwrap_or_else(PoisonError::into_inner);
            let endpoint = match webhook_admin::find(guard.webhook_store().as_ref(), &id) {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    sender.send(UiMessage::WebhookFailed(error.to_string()));
                    return;
                }
            };
            sender.send(UiMessage::WebhookTest {
                id: id.clone(),
                state: WebhookTestState::Sending,
            });
            let report = guard.send_webhook_test(&endpoint);
            drop(guard);
            sender.send(UiMessage::WebhookTest {
                id,
                state: WebhookTestState::Done(report),
            });
        })
    }

    /// Hace un cambio sobre los destinos en un hilo propio. Si sale bien, el servicio aplica la lista nueva y la
    /// interfaz recibe la que quedó guardada; si no, recibe el motivo y no se guardó nada.
    fn change_webhooks(
        &self,
        name: &str,
        change: impl FnOnce(&dyn WebhookEndpointStore) -> Result<(), WebhookAdminError> + Send + 'static,
    ) -> io::Result<()> {
        self.spawn_task(name, move |engine, sender| {
            let guard = engine.read().unwrap_or_else(PoisonError::into_inner);
            let store = guard.webhook_store();
            let message = match change(store.as_ref()) {
                Ok(()) => {
                    if let Err(error) = guard.reload_webhooks() {
                        log::warn!("webhooks: no se aplicó el cambio en caliente: {error}");
                    }
                    UiMessage::Webhooks(read_webhooks(store.as_ref()))
                }
                Err(error) => UiMessage::WebhookFailed(error.to_string()),
            };
            drop(guard);
            sender.send(message);
        })
    }

    /// Pide al engine la imagen de cada emote de `emotes` (la baja a la caché si falta) en un hilo propio, y avisa
    /// `EmoteImage` por cada uno al terminar. Quien llama pide solo los que `EmoteImagesModel::request` devolvió, para
    /// no repetir.
    pub fn fetch_emote_images(&self, emotes: Vec<EmoteImage>) -> io::Result<()> {
        if emotes.is_empty() {
            return Ok(());
        }
        self.spawn_task("emotes", move |engine, sender| {
            let engine = engine.read().unwrap_or_else(PoisonError::into_inner);
            for emote in emotes {
                let done_sender = sender.clone();
                let asked = emote.clone();
                engine.fetch_emote_image(emote, move |result| {
                    let state = match result {
                        Ok(path) => EmoteImageState::Ready(path),
                        Err(error) => EmoteImageState::Failed(error.to_string()),
                    };
                    done_sender.send(UiMessage::EmoteImage {
                        emote: asked,
                        state,
                    });
                });
            }
        })
    }

    /// Pide al engine el avatar de cada usuario de `keys` (lo lee del almacén o lo baja de la plataforma) en un hilo propio, y
    /// avisa `Avatar` por cada uno al terminar. Quien llama pide solo los que `AvatarsModel::request` devolvió, para no
    /// repetir.
    pub fn fetch_avatars(&self, keys: Vec<AvatarKey>) -> io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        self.spawn_task("avatares", move |engine, sender| {
            let engine = engine.read().unwrap_or_else(PoisonError::into_inner);
            for key in keys {
                let done_sender = sender.clone();
                let asked = key.clone();
                engine.fetch_avatar(key, move |resolution| {
                    let image = resolution.avatar.map(|avatar| AvatarImage {
                        format: avatar.format(),
                        bytes: Arc::from(avatar.bytes()),
                    });
                    done_sender.send(UiMessage::Avatar { key: asked, image });
                });
            }
        })
    }

    /// Envía `text` a las plataformas dadas, en un hilo propio, y avisa `ChatSent` con un resultado por plataforma.
    pub fn send_chat(&self, platforms: Vec<Platform>, text: String) -> io::Result<()> {
        let chat = self.chat.clone();
        let sender = self.sender.clone();
        thread::Builder::new()
            .name("syon-ui-envio".to_owned())
            .spawn(move || {
                let reports = chat
                    .send(&platforms, &text)
                    .into_iter()
                    .map(|result| ChatSendReport {
                        platform: result.platform,
                        outcome: result
                            .outcome
                            .map(|_| ())
                            .map_err(|error| error.to_string()),
                    })
                    .collect();
                sender.send(UiMessage::ChatSent(reports));
            })
            .map(drop)
    }

    /// Detiene los hilos del puente y pide parar las plataformas. Se puede llamar más de una vez; también la hace
    /// `Drop`. El engine se libera cuando termina el último hilo que lo use (un inicio de sesión a medias, por
    /// ejemplo).
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        for worker in &self.workers {
            worker.thread().unpark();
        }
        if let Some(engine) = try_read(&self.engine) {
            engine.stop_platforms();
        }
        join_all(std::mem::take(&mut self.workers));
    }

    /// Lanza una orden corta en un hilo propio con el engine y el emisor.
    fn spawn_task(
        &self,
        name: &str,
        job: impl FnOnce(&SharedEngine, &UiSender) + Send + 'static,
    ) -> io::Result<()> {
        let engine = Arc::clone(&self.engine);
        let sender = self.sender.clone();
        thread::Builder::new()
            .name(format!("syon-ui-{name}"))
            .spawn(move || job(&engine, &sender))
            .map(drop)
    }
}

impl Drop for EngineBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Lee las playlists y el contenido de `selected`. Si ya no existe, queda sin abrir.
fn read_library(music: &MusicHandle, selected: Option<String>) -> MusicLibraryData {
    let playlists = match music.playlists() {
        Ok(playlists) => playlists,
        Err(error) => {
            return MusicLibraryData {
                error: Some(error.to_string()),
                ..MusicLibraryData::default()
            };
        }
    };
    let selected = selected.and_then(|wanted| {
        let name = playlists
            .iter()
            .find(|playlist| playlist.name.eq_ignore_ascii_case(wanted.trim()))?
            .name
            .clone();
        let tracks = music.playlist_tracks(&name).ok()?;
        Some(PlaylistContents { name, tracks })
    });
    MusicLibraryData {
        playlists,
        selected,
        error: None,
        loaded: true,
    }
}

/// Lee los destinos de webhooks del almacén como los dibuja la interfaz: sin dirección ni secreto.
fn read_webhooks(store: &dyn WebhookEndpointStore) -> WebhooksState {
    match store.load() {
        Ok(endpoints) => WebhooksState::Loaded(endpoints.iter().map(WebhookRow::from).collect()),
        Err(error) => WebhooksState::Failed(error.to_string()),
    }
}

/// Espera a que terminen los hilos; uno que hizo pánico ya lo dijo el hook de pánico del engine.
fn join_all(workers: Vec<JoinHandle<()>>) {
    for worker in workers {
        let _ = worker.join();
    }
}

/// Lee las asociaciones del almacén para la interfaz.
fn read_mappings(store: &dyn RewardStore) -> MappingsState {
    match store.load() {
        Ok(load) => MappingsState::Loaded {
            mappings: load.mappings,
            warnings: load.warnings,
        },
        Err(error) => MappingsState::Failed(error.to_string()),
    }
}

/// Observador de canjes: anota en la actividad de recompensas lo que hizo SYON con cada uno.
fn reward_observer(sender: UiSender) -> syon_engine::RewardObserver {
    Arc::new(move |event, outcome| {
        let (EventKind::RewardRedeemed { title, .. }, Some(result)) =
            (&event.kind, describe_outcome(outcome))
        else {
            return;
        };
        sender.send(UiMessage::RewardActivity(RewardActivity {
            platform: event.platform,
            title: title.clone(),
            result,
        }));
    })
}

/// Un paso del hilo de estado: lee lo que el engine no anuncia por el bus y envía solo lo que cambió.
fn tick(
    engine: &RwLock<Engine>,
    music: Option<&MusicHandle>,
    overlay_enabled: bool,
    pages: &[OverlayPage],
    sender: &UiSender,
    last: &mut Snapshots,
) {
    // Con el cerrojo tomado para escribir se salta el paso: el siguiente lo recupera.
    let Some(guard) = try_read(engine) else {
        return;
    };
    let statuses = guard.connection_status();
    let overlays = OverlaysModel {
        enabled: overlay_enabled,
        addr: guard.overlay_addr(),
        connections: guard.overlay_connections(),
        pages: pages.to_vec(),
    };
    let own_stats = guard
        .bus()
        .stats()
        .into_iter()
        .find(|stats| stats.name == CONSUMER_NAME);
    drop(guard);

    let music = music.map_or_else(MusicModel::default, |handle| MusicModel {
        available: true,
        now_playing: handle.now_playing(),
        queue: (1..=handle.upcoming_len())
            .filter_map(|position| handle.entry_at(position))
            .collect(),
        volume: handle.volume(),
        failure: handle.last_failure(),
    });
    let load = BusLoad {
        dropped_by_bus: own_stats.as_ref().map_or(0, |stats| stats.dropped),
        dropped_by_bridge: sender.dropped_events(),
        queued: own_stats.map_or(0, |stats| stats.queued),
    };

    if last.connections.changed(&statuses) {
        sender.send(UiMessage::Connections(statuses));
    }
    if last.music.changed(&music) {
        sender.send(UiMessage::Music(music));
    }
    if last.overlays.changed(&overlays) {
        sender.send(UiMessage::Overlays(overlays));
    }
    if last.bus.changed(&load) {
        sender.send(UiMessage::Bus(load));
    }
}

/// El único punto del puente que nombra a GPUI.
///
/// Si el spike (P72) elige un respaldo del ADR-0005, solo cambia este módulo: el resto del puente y los modelos no
/// conocen la biblioteca gráfica.
pub mod gpui_point {
    use super::{Signal, UiReceiver};
    use crate::models::UiState;
    use gpui_kit::{App, Entity, Task};
    use std::sync::Arc;

    /// Lanza en el hilo principal de GPUI la tarea que espera el aviso de `signal`, vacía `receiver` y aplica los
    /// mensajes a `state`. Redibuja solo si algún mensaje cambió el estado. La tarea termina cuando se suelta la
    /// entidad; hay que conservar el [`Task`] devuelto, porque soltarlo la cancela.
    ///
    /// `signal` debe ser el mismo que se entregó al canal como [`Wake`](super::Wake).
    pub fn attach(
        cx: &mut App,
        state: &Entity<UiState>,
        receiver: UiReceiver,
        signal: Arc<Signal>,
    ) -> Task<()> {
        // Referencia débil: la tarea no mantiene viva la entidad y se entera de cuándo la soltaron.
        let state = state.downgrade();
        cx.spawn(async move |cx| {
            loop {
                signal.notified().await;
                let batch = receiver.drain();
                if batch.is_empty() {
                    continue;
                }
                let updated = state.update(cx, |state, cx| {
                    let mut changed = false;
                    for message in batch {
                        changed |= state.apply(message);
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::atomic::AtomicUsize, task::Wake as TaskWake, thread::ThreadId};
    use syon_domain::Timestamp;

    /// Cuenta cuántas veces se despertó.
    #[derive(Default)]
    struct CountingWake(AtomicUsize);

    impl Wake for CountingWake {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl CountingWake {
        fn count(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    /// Despierta al hilo que espera en [`block_on`].
    struct ThreadWaker(thread::Thread);

    impl TaskWake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    /// Ejecutor mínimo para probar futuros sin GPUI ni `tokio`.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = Box::pin(future);
        let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
            thread::park_timeout(Duration::from_secs(5));
        }
    }

    fn event(ms: i64) -> Arc<Event> {
        Arc::new(Event {
            platform: Platform::Kick,
            received_at: Timestamp::from_unix_ms(ms),
            kind: EventKind::StreamEnded,
        })
    }

    fn counting_channel(capacity: usize) -> (UiSender, UiReceiver, Arc<CountingWake>) {
        let wake = Arc::new(CountingWake::default());
        let (sender, receiver) = channel(capacity, wake.clone());
        (sender, receiver, wake)
    }

    #[test]
    fn un_aviso_anterior_a_la_espera_no_se_pierde_y_varios_valen_por_uno() {
        let signal = Signal::new();
        signal.wake();
        signal.wake();
        block_on(signal.notified());
        // El aviso se bajó: ahora hace falta uno nuevo.
        let mut waiting = Box::pin(signal.notified());
        let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
        assert!(
            waiting
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        signal.wake();
        assert!(
            waiting
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_ready()
        );
    }

    #[test]
    fn un_aviso_desde_otro_hilo_despierta_al_que_espera() {
        let signal = Arc::new(Signal::new());
        let remote = Arc::clone(&signal);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            remote.wake();
        });
        block_on(signal.notified());
        handle.join().unwrap();
    }

    #[test]
    fn el_canal_entrega_en_orden_y_despierta_por_cada_mensaje() {
        let (sender, receiver, wake) = counting_channel(8);
        assert_eq!(sender.send_event(event(1)), Delivery::Delivered);
        assert!(sender.send(UiMessage::SettingsFailed("x".to_owned())));
        assert_eq!(wake.count(), 2);
        let batch = receiver.drain();
        assert!(matches!(&batch[0], UiMessage::Event(e) if e.received_at.as_unix_ms() == 1));
        assert!(matches!(&batch[1], UiMessage::SettingsFailed(reason) if reason == "x"));
        assert!(receiver.try_recv().is_none());
    }

    #[test]
    fn con_la_cola_de_eventos_llena_se_descarta_y_se_cuenta_sin_bloquear() {
        let (sender, receiver, _) = counting_channel(2);
        assert_eq!(sender.send_event(event(1)), Delivery::Delivered);
        assert_eq!(sender.send_event(event(2)), Delivery::Delivered);
        assert_eq!(sender.send_event(event(3)), Delivery::Dropped);
        assert_eq!(sender.send_event(event(4)), Delivery::Dropped);
        assert_eq!(sender.dropped_events(), 2);
        // Al recoger, vuelve a haber sitio.
        assert_eq!(receiver.drain().len(), 2);
        assert_eq!(sender.send_event(event(5)), Delivery::Delivered);
    }

    #[test]
    fn los_mensajes_que_no_son_eventos_no_se_descartan_con_la_cola_llena() {
        let (sender, receiver, _) = counting_channel(1);
        assert_eq!(sender.send_event(event(1)), Delivery::Delivered);
        assert_eq!(sender.send_event(event(2)), Delivery::Dropped);
        for n in 0..10 {
            assert!(sender.send(UiMessage::SettingsFailed(n.to_string())));
        }
        assert_eq!(receiver.drain().len(), 11);
    }

    #[test]
    fn sin_interfaz_el_emisor_lo_nota() {
        let (sender, receiver, wake) = counting_channel(4);
        drop(receiver);
        assert!(!sender.send(UiMessage::SettingsFailed("x".to_owned())));
        assert_eq!(sender.send_event(event(1)), Delivery::Disconnected);
        assert_eq!(wake.count(), 0);
    }

    #[test]
    fn el_hilo_del_puente_pasa_los_eventos_y_termina_con_la_fuente() {
        let (sender, receiver, _) = counting_channel(16);
        let (source_tx, source_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_pump(
            move || match source_rx.try_recv() {
                Ok(event) => SourcePoll::Event(event),
                Err(mpsc::TryRecvError::Empty) => SourcePoll::Empty,
                Err(mpsc::TryRecvError::Disconnected) => SourcePoll::Closed,
            },
            sender,
            stop,
        )
        .unwrap();
        for ms in 0..5 {
            source_tx.send(event(ms)).unwrap();
        }
        drop(source_tx);
        handle.join().unwrap();
        assert_eq!(receiver.drain().len(), 5);
    }

    #[test]
    fn el_hilo_del_puente_se_detiene_al_levantar_la_bandera() {
        let (sender, _receiver, _) = counting_channel(4);
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_pump(|| SourcePoll::Empty, sender, Arc::clone(&stop)).unwrap();
        stop.store(true, Ordering::Release);
        handle.thread().unpark();
        handle.join().unwrap();
    }

    #[test]
    fn el_hilo_del_puente_termina_si_la_interfaz_deja_de_escuchar() {
        let (sender, receiver, _) = counting_channel(4);
        drop(receiver);
        let handle = spawn_pump(
            || SourcePoll::Event(event(1)),
            sender,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn el_temporizador_repite_hasta_que_se_levanta_la_bandera() {
        let ticks = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let counter = Arc::clone(&ticks);
        let handle = spawn_ticker(
            "prueba",
            Duration::from_millis(5),
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
            },
            Arc::clone(&stop),
        )
        .unwrap();
        while ticks.load(Ordering::SeqCst) < 3 {
            thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Release);
        handle.thread().unpark();
        handle.join().unwrap();
    }

    fn login_states(receiver: &UiReceiver) -> Vec<LoginState> {
        receiver
            .drain()
            .into_iter()
            .filter_map(|message| match message {
                UiMessage::Login { state, .. } => Some(state),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn el_inicio_de_sesion_corre_en_otro_hilo_y_anuncia_cada_paso() {
        let (sender, receiver, _) = counting_channel(4);
        let caller: ThreadId = thread::current().id();
        let handle = spawn_login(&sender, Platform::Twitch, move |sender| {
            assert_ne!(
                thread::current().id(),
                caller,
                "no debe correr en el hilo de dibujo"
            );
            sender.send(UiMessage::Login {
                platform: Platform::Twitch,
                state: LoginState::WaitingBrowser {
                    url: "https://ejemplo.test/auth".to_owned(),
                },
            });
            Ok(LoginOutcome::NewLogin)
        })
        .unwrap();
        handle.join().unwrap();
        assert_eq!(
            login_states(&receiver),
            [
                LoginState::Working,
                LoginState::WaitingBrowser {
                    url: "https://ejemplo.test/auth".to_owned()
                },
                LoginState::Done(LoginOutcome::NewLogin),
            ]
        );
    }

    #[test]
    fn un_inicio_de_sesion_fallido_avisa_el_motivo() {
        let (sender, receiver, _) = counting_channel(4);
        spawn_login(&sender, Platform::Kick, |_| {
            Err(LoginError::Failed("el navegador no respondió".to_owned()))
        })
        .unwrap()
        .join()
        .unwrap();
        assert_eq!(
            login_states(&receiver),
            [
                LoginState::Working,
                LoginState::Failed("el navegador no respondió".to_owned())
            ]
        );
    }

    #[test]
    fn solo_se_anota_un_valor_si_cambio() {
        let mut last = Latest::new();
        assert!(last.changed(&1));
        assert!(!last.changed(&1));
        assert!(last.changed(&2));
        assert!(last.changed(&1));
    }

    #[test]
    fn el_resultado_de_un_canje_se_describe_en_espanol_y_lo_ajeno_se_ignora() {
        assert_eq!(describe_outcome(&RewardOutcome::Ignored), None);
        assert_eq!(
            describe_outcome(&RewardOutcome::NoMapping).as_deref(),
            Some("sin medio asociado")
        );
        assert_eq!(
            describe_outcome(&RewardOutcome::Shown).as_deref(),
            Some("alerta enviada al overlay")
        );
        let missing =
            describe_outcome(&RewardOutcome::MissingFile("/tmp/falta.png".into())).unwrap();
        assert!(missing.contains("/tmp/falta.png"), "{missing}");
    }

    #[test]
    fn el_observador_solo_anota_canjes() {
        let (sender, receiver, _) = counting_channel(4);
        let observer = reward_observer(sender);
        let redeemed = Event {
            platform: Platform::Twitch,
            received_at: Timestamp::from_unix_ms(1),
            kind: EventKind::RewardRedeemed {
                user: syon_domain::User::new("ana"),
                title: "Hidrátate".to_owned(),
                input: None,
            },
        };
        observer(&redeemed, &RewardOutcome::Shown);
        observer(&event(2), &RewardOutcome::Ignored);
        observer(&redeemed, &RewardOutcome::Ignored);
        let batch = receiver.drain();
        assert_eq!(batch.len(), 1);
        let UiMessage::RewardActivity(activity) = &batch[0] else {
            panic!("se esperaba una actividad: {:?}", batch[0]);
        };
        assert_eq!(activity.title, "Hidrátate");
        assert_eq!(activity.platform, Platform::Twitch);
    }

    /// Almacén en memoria para probar la lectura de asociaciones sin SQLite.
    struct FixedStore(Result<syon_app::RewardsLoad, ()>);

    impl RewardStore for FixedStore {
        fn load(&self) -> Result<syon_app::RewardsLoad, syon_app::RewardStoreError> {
            self.0
                .clone()
                .map_err(|()| syon_app::RewardStoreError::Invalid {
                    path: "rewards.sqlite3".into(),
                    detail: "ilegible".to_owned(),
                })
        }

        fn save(&self, _: &[syon_app::RewardMapping]) -> Result<(), syon_app::RewardStoreError> {
            Ok(())
        }
    }

    #[test]
    fn las_asociaciones_leidas_llevan_sus_avisos_y_un_almacen_ilegible_dice_por_que() {
        let load = syon_app::RewardsLoad {
            mappings: Vec::new(),
            warnings: vec!["una descartada".to_owned()],
        };
        match read_mappings(&FixedStore(Ok(load))) {
            MappingsState::Loaded { mappings, warnings } => {
                assert!(mappings.is_empty());
                assert_eq!(warnings, ["una descartada"]);
            }
            other => panic!("{other:?}"),
        }
        match read_mappings(&FixedStore(Err(()))) {
            MappingsState::Failed(reason) => assert!(reason.contains("ilegible"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn el_arranque_se_cuenta_como_en_marcha_o_con_su_motivo() {
        use syon_engine::{PlatformStartError, PlatformStartWarning};
        let started = PlatformStart {
            platform: Platform::Kick,
            outcome: Ok(()),
            warnings: vec![PlatformStartWarning::AnonymousWithoutCredentials],
        };
        let StartState::Started { warnings } = start_state(&started) else {
            panic!("debía estar en marcha");
        };
        assert_eq!(warnings.len(), 1);
        let failed = PlatformStart {
            platform: Platform::Kick,
            outcome: Err(PlatformStartError::MissingChannel),
            warnings: Vec::new(),
        };
        assert_eq!(
            start_state(&failed),
            StartState::Failed(PlatformStartError::MissingChannel.to_string())
        );
    }
}
