//! La voz del engine: una cola acotada de frases y un único trabajador que las sintetiza y las
//! reproduce de una en una (diseño 006, sección 6).
//!
//! El bus nunca espera al motor: quien tiene una frase solo llama a [`TtsHandle::speak`], que
//! encola sin esperar, y la síntesis y el sonido ocurren en la tarea del trabajador.

use crate::{
    EventBus,
    chat::SenderRegistry,
    commands::{authorized, contains_any, is_ignored},
};
use std::{
    collections::VecDeque,
    future::{Future, poll_fn},
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};
use syon_app::{
    AudioClip, AudioPlayer, ChatSettings, MAX_SPEECH_CHARS, PlayError, SpeechText, SynthFuture,
    TtsEngine, TtsError, TtsSettings,
};
use syon_domain::{ChatEmote, Event, EventKind};
use syon_tts_rodio::RodioPlayer;
use syon_tts_supertonic::{SupertonicEngine, VoiceLibrary, is_model_complete};
use tokio::{
    runtime::Handle,
    sync::{Notify, oneshot, watch},
    task::JoinHandle,
};

/// Intervalo mínimo entre dos avisos de frases descartadas por la cola llena.
const DROP_WARNING_INTERVAL: Duration = Duration::from_secs(1);
/// Intervalo mínimo entre dos avisos de fallo del motor o del reproductor. Es más largo porque un
/// motor sin instalar fallaría con cada mensaje del chat.
const FAILURE_WARNING_INTERVAL: Duration = Duration::from_secs(10);

/// Carpeta del modelo Supertonic-3, junto al ejecutable en `resources/tts/` o en `models/` dentro de la
/// caché.
const MODEL_DIR_NAME: &str = "supertonic-3-int8-2026-05-11";

/// Si el modelo de voz está instalado, junto al ejecutable o en la caché.
pub(crate) fn is_model_installed(cache_dir: &Path) -> bool {
    is_model_complete(&installed_model_dir(cache_dir))
}

fn installed_model_dir(cache_dir: &Path) -> PathBuf {
    if let Ok(executable) = std::env::current_exe()
        && let Some(parent) = executable.parent()
    {
        let beside_executable = parent.join("resources").join("tts").join(MODEL_DIR_NAME);
        if is_model_complete(&beside_executable) {
            return beside_executable;
        }
    }
    cache_dir.join("models").join(MODEL_DIR_NAME)
}

/// Motor vacío usado mientras el modelo integrado no está disponible.
struct UnavailableTts;

impl TtsEngine for UnavailableTts {
    fn synthesize<'a>(&'a self, _text: &'a SpeechText, _out_dir: &'a Path) -> SynthFuture<'a> {
        Box::pin(async { Err(TtsError::NotAvailable) })
    }
}

/// Limita un aviso repetido: deja pasar el primero y después uno por intervalo, contando los que
/// calló entre medias.
struct Throttle {
    interval: Duration,
    last: Option<Instant>,
    suppressed: u64,
}

impl Throttle {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: None,
            suppressed: 0,
        }
    }

    /// `Some(n)` si toca escribir el aviso, con los `n` que se callaron desde el anterior; `None` si
    /// este se calla.
    fn allow(&mut self, now: Instant) -> Option<u64> {
        match self.last {
            Some(last) if now.saturating_duration_since(last) < self.interval => {
                self.suppressed = self.suppressed.saturating_add(1);
                None
            }
            _ => {
                self.last = Some(now);
                Some(std::mem::take(&mut self.suppressed))
            }
        }
    }
}

/// Estado que comparten el manejador y el trabajador.
struct Shared {
    queue: Mutex<VecDeque<QueuedSpeech>>,
    capacity: usize,
    /// Despierta al trabajador cuando llega una frase; guarda un aviso si no estaba esperando.
    wake: Notify,
    /// Cada `stop` suma uno: el trabajador corta la frase en curso si el valor cambió desde que la
    /// tomó. Un `watch` no pierde el aviso aunque el trabajador no esté esperando en ese instante.
    stop: watch::Sender<u64>,
    /// Verdadero mientras una frase se sintetiza o suena. La música lo usa para bajar su volumen.
    speaking: watch::Sender<bool>,
    dropped: AtomicU64,
    drop_warning: Mutex<Throttle>,
}

impl Shared {
    fn pop(&self) -> Option<QueuedSpeech> {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}

/// Frase encolada y, opcionalmente, canal que espera su resultado.
struct QueuedSpeech {
    text: SpeechText,
    /// Voz pedida para esta frase; sin ella, la elegida.
    voice: Option<u32>,
    completion: Option<oneshot::Sender<Result<(), TtsError>>>,
}

/// Manejador de la voz. Es barato de clonar: las copias comparten la misma cola y el mismo
/// trabajador.
#[derive(Clone)]
pub struct TtsHandle {
    shared: Arc<Shared>,
}

impl TtsHandle {
    /// Valida `text` con [`SpeechText::new`] y lo encola sin esperar. Con la cola llena descarta la
    /// frase **más antigua**, porque una frase de chat vieja ya no importa, y la cuenta; el contador
    /// se anota en el registro como `tts: N frases descartadas`, sin el texto.
    ///
    /// Devuelve el error de validación si el texto queda vacío o es demasiado largo.
    pub fn speak(&self, text: &str) -> Result<(), TtsError> {
        self.enqueue(text, None)
    }

    /// Como [`Self::speak`], pero con la voz `voice`, para oírla sin guardarla.
    pub fn preview(&self, text: &str, voice: u32) -> Result<(), TtsError> {
        self.enqueue(text, Some(voice))
    }

    fn enqueue(&self, text: &str, voice: Option<u32>) -> Result<(), TtsError> {
        let text = SpeechText::new(text)?;
        let displaced = {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let displaced = queue.len() >= self.shared.capacity;
            if displaced
                && let Some(oldest) = queue.pop_front()
                && let Some(completion) = oldest.completion
            {
                let _ = completion.send(Err(TtsError::Failed(
                    "la frase anterior fue descartada".to_owned(),
                )));
            }
            queue.push_back(QueuedSpeech {
                text,
                voice,
                completion: None,
            });
            displaced
        };
        self.shared.wake.notify_one();
        if displaced {
            self.count_dropped();
        }
        Ok(())
    }

    /// Encola una frase y espera hasta que termine de sintetizarse y reproducirse.
    ///
    /// Conserva `speak` como API no bloqueante para chat y el bus. Los errores de síntesis,
    /// reproducción o corte se devuelven a quien pidió la espera.
    pub async fn speak_and_wait(&self, text: &str) -> Result<(), TtsError> {
        let text = SpeechText::new(text)?;
        let (completion, result) = oneshot::channel();
        let displaced = {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let displaced = queue.len() >= self.shared.capacity;
            if displaced
                && let Some(oldest) = queue.pop_front()
                && let Some(old_completion) = oldest.completion
            {
                let _ = old_completion.send(Err(TtsError::Failed(
                    "la frase anterior fue descartada".to_owned(),
                )));
            }
            queue.push_back(QueuedSpeech {
                text,
                voice: None,
                completion: Some(completion),
            });
            displaced
        };
        self.shared.wake.notify_one();
        if displaced {
            self.count_dropped();
        }
        result.await.map_err(|_| {
            TtsError::Failed("la voz se detuvo antes de terminar la frase".to_owned())
        })?
    }

    /// Vacía la cola y corta la frase en curso: el proceso del motor se mata y el sonido se
    /// detiene. Lo que se diga después suena con normalidad.
    pub fn stop(&self) {
        let queued = std::mem::take(
            &mut *self
                .shared
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for phrase in queued {
            if let Some(completion) = phrase.completion {
                let _ = completion.send(Err(TtsError::Failed(
                    "la voz se detuvo antes de terminar la frase".to_owned(),
                )));
            }
        }
        self.shared.stop.send_modify(|count| *count += 1);
    }

    /// Frases que esperan turno, sin contar la que suena.
    pub fn queued(&self) -> usize {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Frases descartadas desde el arranque por tener la cola llena.
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    fn count_dropped(&self) {
        let total = self.shared.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        let due = self
            .shared
            .drop_warning
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .allow(Instant::now())
            .is_some();
        // El aviso se escribe con el cerrojo ya soltado.
        if due {
            log::warn!("tts: {total} frases descartadas");
        }
    }
}

/// La voz en marcha: el manejador y las tareas que la sirven. Al soltarla, corta lo que suene y
/// detiene las tareas.
pub(crate) struct TtsService {
    handle: TtsHandle,
    tasks: Vec<JoinHandle<()>>,
}

impl TtsService {
    /// Lanza el trabajador en `runtime`. `capacity` es el número de frases en espera (como mínimo
    /// una) y `out_dir` la carpeta donde el motor deja el audio.
    pub(crate) fn start(
        runtime: &Handle,
        capacity: usize,
        engine: Arc<dyn TtsEngine>,
        player: Arc<dyn AudioPlayer>,
        out_dir: PathBuf,
    ) -> Self {
        let (stop, _) = watch::channel(0);
        let (speaking, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            capacity: capacity.max(1),
            wake: Notify::new(),
            stop,
            speaking,
            dropped: AtomicU64::new(0),
            drop_warning: Mutex::new(Throttle::new(DROP_WARNING_INTERVAL)),
        });
        let worker = runtime.spawn(run_worker(Arc::clone(&shared), engine, player, out_dir));
        Self {
            handle: TtsHandle { shared },
            tasks: vec![worker],
        }
    }

    /// Arranca la voz con Supertonic-3 como motor y `rodio` como reproductor, según `[tts]`. El motor
    /// carga el modelo aquí, una sola vez; si falta o está incompleto, la voz queda como no disponible y
    /// cada frase falla con un aviso, sin detener el engine. `rodio` no toca el dispositivo hasta
    /// la primera frase.
    pub(crate) fn with_adapters(
        runtime: &Handle,
        settings: &TtsSettings,
        cache_dir: &Path,
        voices: &VoiceLibrary,
    ) -> Self {
        let model_dir = installed_model_dir(cache_dir);
        let engine: Arc<dyn TtsEngine> =
            match SupertonicEngine::new(&settings.supertonic, &model_dir, voices.clone()) {
                Ok(engine) => {
                    Arc::new(engine.with_timeout(Duration::from_secs(settings.timeout_seconds)))
                }
                Err(_) => {
                    log::warn!("tts: el modelo Supertonic-3 integrado no está instalado");
                    Arc::new(UnavailableTts)
                }
            };
        let player = Arc::new(RodioPlayer::new(&settings.audio));
        Self::start(
            runtime,
            settings.queue_size,
            engine,
            player,
            cache_dir.join("tts"),
        )
    }

    /// Suscribe al bus un consumidor que lee el chat que pase el filtro (diseño 006, sección 6).
    /// Solo llama a [`TtsHandle::speak`], que no espera: la voz es lenta y el bus nunca lo es.
    pub(crate) fn read_chat(
        &mut self,
        runtime: &Handle,
        bus: &EventBus,
        tts: watch::Receiver<TtsSettings>,
        chat: watch::Receiver<ChatSettings>,
        sent: SenderRegistry,
    ) {
        let mut receiver = bus.subscribe("tts_chat", 256);
        let handle = self.handle.clone();
        self.tasks.push(runtime.spawn(async move {
            while let Some(event) = receiver.recv().await {
                let text = {
                    let tts = tts.borrow();
                    if !tts.read_chat {
                        continue;
                    }
                    let chat = chat.borrow();
                    speech_for(&tts, &chat, &event, &sent)
                };
                if let Some(text) = text {
                    // El texto ya pasó la limpieza: solo falla si no queda nada que leer.
                    let _ = handle.speak(&text);
                }
            }
        }));
    }

    pub(crate) fn handle(&self) -> TtsHandle {
        self.handle.clone()
    }

    /// Canal que vale `true` mientras una frase se sintetiza o suena (la música baja su volumen).
    pub(crate) fn speaking(&self) -> watch::Receiver<bool> {
        self.handle.shared.speaking.subscribe()
    }
}

impl Drop for TtsService {
    fn drop(&mut self) {
        self.handle.stop();
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Por qué no sonó una frase.
enum Failure {
    Synthesis(TtsError),
    Playback(PlayError),
}

impl Failure {
    /// Texto para el registro. Nunca lleva la frase: ni el motor ni el reproductor la reciben en
    /// sus errores, y aquí tampoco se pasa.
    fn message(&self) -> String {
        match self {
            Self::Synthesis(error) => error.to_string(),
            Self::Playback(error) => format!("no se pudo reproducir la voz: {error}"),
        }
    }
}

/// El WAV de una frase, que se borra al soltarlo: al terminar, al fallar y al cortar la frase.
struct ClipFile(AudioClip);

impl Drop for ClipFile {
    fn drop(&mut self) {
        // Si ya no existe, no hay nada que borrar.
        let _ = std::fs::remove_file(&self.0.path);
    }
}

async fn run_worker(
    shared: Arc<Shared>,
    engine: Arc<dyn TtsEngine>,
    player: Arc<dyn AudioPlayer>,
    out_dir: PathBuf,
) {
    let mut stop = shared.stop.subscribe();
    let mut failures = Throttle::new(FAILURE_WARNING_INTERVAL);
    loop {
        // Se marca lo visto antes de tomar la frase: un `stop` posterior corta esta frase y uno
        // anterior ya vació la cola.
        drop(stop.borrow_and_update());
        let Some(phrase) = shared.pop() else {
            shared.wake.notified().await;
            continue;
        };
        let work = speak_one(engine.as_ref(), player.as_ref(), &phrase, &out_dir);
        shared.speaking.send_replace(true);
        let outcome = until_stopped(work, stop.changed()).await;
        shared.speaking.send_replace(false);
        match outcome {
            Some(Ok(())) => {
                if let Some(completion) = phrase.completion {
                    let _ = completion.send(Ok(()));
                }
            }
            Some(Err(failure)) => {
                if let Some(completion) = phrase.completion {
                    let _ = completion.send(Err(failure_as_tts_error(&failure)));
                }
                report(&mut failures, &failure);
            }
            None => {
                if let Some(completion) = phrase.completion {
                    let _ =
                        completion.send(Err(TtsError::Failed("la frase fue cortada".to_owned())));
                }
                log::debug!("tts: frase cortada");
            }
        }
    }
}

/// Espera a `work` y devuelve su resultado, o `None` si `stopped` termina antes; en ese caso `work`
/// se suelta, lo que mata el proceso del motor y corta el sonido. Si ambos están listos gana
/// `work`. Se escribe a mano para no depender de la función `macros` de `tokio` (`select!`).
pub(crate) async fn until_stopped<T>(
    work: impl Future<Output = T>,
    stopped: impl Future,
) -> Option<T> {
    let mut work = pin!(work);
    let mut stopped = pin!(stopped);
    poll_fn(|cx| {
        if let Poll::Ready(result) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(result));
        }
        if stopped.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

/// Sintetiza y reproduce una frase, fragmento a fragmento cuando el motor lo divide. Mientras
/// suena un fragmento, sintetiza el siguiente en paralelo. Cada archivo se borra al salir.
async fn speak_one(
    engine: &dyn TtsEngine,
    player: &dyn AudioPlayer,
    phrase: &QueuedSpeech,
    out_dir: &Path,
) -> Result<(), Failure> {
    let synthesize = |chunk| match phrase.voice {
        Some(voice) => engine.synthesize_with_voice(voice, chunk, out_dir),
        None => engine.synthesize(chunk, out_dir),
    };
    let chunks = engine.split_for_streaming(&phrase.text);
    if chunks.is_empty() {
        return Err(Failure::Synthesis(TtsError::Failed(
            "no hay nada que leer en el texto".into(),
        )));
    }
    let first = synthesize(&chunks[0]).await.map_err(Failure::Synthesis)?;
    let mut current = ClipFile(first);
    for next_chunk in &chunks[1..] {
        let play_fut = player.play(&current.0);
        let synth_fut = synthesize(next_chunk);
        let (play_res, synth_res) = join_two(play_fut, synth_fut).await;
        // Envuelve el siguiente clip antes de propagar errores para no dejar archivos huérfanos.
        let next_clip = synth_res.map(ClipFile);
        play_res.map_err(Failure::Playback)?;
        current = next_clip.map_err(Failure::Synthesis)?;
    }
    player.play(&current.0).await.map_err(Failure::Playback)
}

/// Espera a que terminen dos futuros en paralelo (sin depender de `tokio::join!`).
async fn join_two<A, B>(first: impl Future<Output = A>, second: impl Future<Output = B>) -> (A, B) {
    let mut first = pin!(first);
    let mut second = pin!(second);
    let mut out_a: Option<A> = None;
    let mut out_b: Option<B> = None;
    poll_fn(|cx| {
        if out_a.is_none()
            && let Poll::Ready(res) = first.as_mut().poll(cx)
        {
            out_a = Some(res);
        }
        if out_b.is_none()
            && let Poll::Ready(res) = second.as_mut().poll(cx)
        {
            out_b = Some(res);
        }
        if out_a.is_some()
            && out_b.is_some()
            && let (Some(a), Some(b)) = (out_a.take(), out_b.take())
        {
            return Poll::Ready((a, b));
        }
        Poll::Pending
    })
    .await
}

fn report(failures: &mut Throttle, failure: &Failure) {
    if let Some(silenced) = failures.allow(Instant::now()) {
        if silenced == 0 {
            log::warn!("tts: {}", failure.message());
        } else {
            log::warn!(
                "tts: {} ({silenced} avisos más callados)",
                failure.message()
            );
        }
    }
}

fn failure_as_tts_error(failure: &Failure) -> TtsError {
    match failure {
        Failure::Synthesis(error) => error.clone(),
        Failure::Playback(error) => {
            TtsError::Failed(format!("no se pudo reproducir la voz: {error}"))
        }
    }
}

/// Máximo de caracteres del nombre del autor que se lee.
const MAX_AUTHOR_CHARS: usize = 40;

/// Como [`chat_speech`], pero además descarta el eco de lo que SYON mismo envió al chat (respuestas de
/// comandos, shoutouts, mensajes de la consola): vuelve desde la cuenta autenticada y, con
/// `read_own_messages`, no debe leerse como si lo hubiera escrito quien administra el canal.
pub(crate) fn speech_for(
    tts: &TtsSettings,
    chat: &ChatSettings,
    event: &Event,
    sent: &SenderRegistry,
) -> Option<String> {
    if let EventKind::Chat(message) = &event.kind
        && message.is_self == Some(true)
        && tts.read_own_messages
        && sent.consume_own_echo(event.platform, message)
    {
        return None;
    }
    chat_speech(tts, chat, event)
}

/// Lo que hay que leer de un evento del bus, o `None` si no se lee. Un mensaje se lee solo si:
///
/// - es de otra persona (`is_self` es `Some(false)`) o, con `read_own_messages`, de la cuenta
///   autenticada (`Some(true)`); uno de procedencia desconocida (`None`) nunca se lee;
/// - su plataforma está en `[tts] platforms` (vacío admite todas), su autor alcanza `min_role` y no
///   está en `ignored_users`;
/// - no contiene ninguna de las `blocked_phrases` de `[chat]` (el criterio del diseño 005);
/// - no empieza por el prefijo de comando de `[chat]`, que tiene su propio camino;
/// - después de limpiarlo queda algo con letras o números.
pub(crate) fn chat_speech(tts: &TtsSettings, chat: &ChatSettings, event: &Event) -> Option<String> {
    let EventKind::Chat(message) = &event.kind else {
        return None;
    };
    match message.is_self {
        Some(false) => {}
        Some(true) if tts.read_own_messages => {}
        _ => return None,
    }
    if !tts.platforms.is_empty() && !tts.platforms.contains(&event.platform) {
        return None;
    }
    if !authorized(tts.min_role, message.roles) || is_ignored(&tts.ignored_users, message) {
        return None;
    }
    if contains_any(&chat.blocked_phrases, &message.text.to_lowercase()) {
        return None;
    }
    if !chat.prefix.is_empty() && message.text.trim_start().starts_with(&chat.prefix) {
        return None;
    }
    let spoken = clean(
        &without_emotes(&message.text, &message.emotes),
        tts.max_chars.min(MAX_SPEECH_CHARS),
    )?;
    if !tts.read_author {
        return Some(spoken);
    }
    let author = clean(&message.author.name, MAX_AUTHOR_CHARS);
    let text = match author {
        Some(author) => format!("{author} dice: {spoken}"),
        None => spoken,
    };
    Some(text.chars().take(MAX_SPEECH_CHARS).collect())
}

/// El texto sin los emotes, que no se leen (como los emojis). Cada emote se sustituye por un espacio para que
/// no se peguen las palabras de a su lado. Los desplazamientos son bytes del texto original; uno fuera del
/// texto, partido por la mitad de un carácter o solapado con otro se ignora en lugar de fallar.
fn without_emotes(text: &str, emotes: &[ChatEmote]) -> String {
    let mut spans: Vec<(usize, usize)> = emotes
        .iter()
        .filter(|emote| {
            emote.start < emote.end
                && emote.end <= text.len()
                && text.is_char_boundary(emote.start)
                && text.is_char_boundary(emote.end)
        })
        .map(|emote| (emote.start, emote.end))
        .collect();
    spans.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end) in spans {
        if start < cursor {
            continue;
        }
        out.push_str(&text[cursor..start]);
        out.push(' ');
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Deja un texto listo para leerlo: una sola línea, con los enlaces como «enlace», sin guiones al
/// inicio (que un programa podría tomar por una opción), recortado a `max_chars` caracteres y solo
/// si queda algo con letras o números (lo que sean emojis o símbolos no se lee).
fn clean(text: &str, max_chars: usize) -> Option<String> {
    let mut words: Vec<&str> = Vec::new();
    for token in text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|token| !token.is_empty())
    {
        if is_link(token) {
            // Varios enlaces seguidos suenan como uno.
            if words.last() != Some(&"enlace") {
                words.push("enlace");
            }
        } else {
            words.push(token);
        }
    }
    let joined = words.join(" ");
    let body = joined.trim_start_matches(|c: char| c == '-' || c.is_whitespace());
    if !body.chars().any(char::is_alphanumeric) {
        return None;
    }
    let limited: String = body.chars().take(max_chars).collect();
    let limited = limited.trim_end();
    (!limited.is_empty()).then(|| limited.to_owned())
}

/// Si una palabra es un enlace: lleva `://` o empieza por `www.`, sin distinguir mayúsculas.
fn is_link(token: &str) -> bool {
    let lowered = token.to_lowercase();
    lowered.contains("://") || lowered.starts_with("www.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::atomic::AtomicBool};

    #[test]
    fn el_modelo_cae_a_la_carpeta_cache_sin_modelo_instalado() {
        let cache =
            std::env::temp_dir().join(format!("syon-model-fallback-{}", std::process::id()));
        assert_eq!(
            installed_model_dir(&cache),
            cache.join("models").join(MODEL_DIR_NAME)
        );
    }
    use syon_app::{ChatUserFilter, EventSink, MinimumChatRole, PlayFuture, SynthFuture};
    use syon_domain::{ChatMessage, ChatRoles, MessageId, Platform, Timestamp, User};
    use tokio::runtime::{Builder, Runtime};

    /// Marca que se soltó el futuro del motor, es decir, que se cortó la síntesis.
    struct CutFlag(Arc<AtomicBool>);

    impl Drop for CutFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Motor falso: escribe un archivo de verdad, anota cada texto y puede fallar o esperar.
    #[derive(Default)]
    struct FakeEngine {
        texts: Mutex<Vec<String>>,
        /// Voces pedidas por llamada: solo las de las pruebas de voz.
        voices: Mutex<Vec<u32>>,
        fail_first: AtomicBool,
        /// Con `true`, la síntesis se queda esperando hasta que se abra.
        gate: Mutex<Option<Arc<Notify>>>,
        cut: Arc<AtomicBool>,
        counter: AtomicU64,
    }

    impl TtsEngine for FakeEngine {
        fn synthesize<'a>(&'a self, text: &'a SpeechText, out_dir: &'a Path) -> SynthFuture<'a> {
            Box::pin(async move {
                self.texts.lock().unwrap().push(text.as_str().to_owned());
                let _cut = CutFlag(Arc::clone(&self.cut));
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                if self.fail_first.swap(false, Ordering::SeqCst) {
                    return Err(TtsError::Failed("el programa terminó con error".into()));
                }
                fs::create_dir_all(out_dir).unwrap();
                let n = self.counter.fetch_add(1, Ordering::SeqCst);
                let path = out_dir.join(format!("clip-{n}.wav"));
                fs::write(&path, b"RIFF").unwrap();
                // Un clip entregado ya no se considera cortado.
                std::mem::forget(_cut);
                Ok(AudioClip { path })
            })
        }

        fn synthesize_with_voice<'a>(
            &'a self,
            voice: u32,
            text: &'a SpeechText,
            out_dir: &'a Path,
        ) -> SynthFuture<'a> {
            self.voices.lock().unwrap().push(voice);
            self.synthesize(text, out_dir)
        }
    }

    /// Reproductor falso: anota qué sonó (y que el archivo existía) y puede fallar.
    #[derive(Default)]
    struct FakePlayer {
        played: Mutex<Vec<bool>>,
        fail: AtomicBool,
    }

    impl AudioPlayer for FakePlayer {
        fn play<'a>(&'a self, clip: &'a AudioClip) -> PlayFuture<'a> {
            Box::pin(async move {
                self.played.lock().unwrap().push(clip.path.is_file());
                if self.fail.load(Ordering::SeqCst) {
                    return Err(PlayError::NoDevice);
                }
                Ok(())
            })
        }
    }

    struct Fixture {
        runtime: Runtime,
        service: TtsService,
        engine: Arc<FakeEngine>,
        player: Arc<FakePlayer>,
        dir: PathBuf,
    }

    fn fixture(name: &str, capacity: usize) -> Fixture {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let engine = Arc::new(FakeEngine::default());
        let player = Arc::new(FakePlayer::default());
        let dir = std::env::temp_dir().join(format!("syon-tts-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let service = TtsService::start(
            runtime.handle(),
            capacity,
            engine.clone(),
            player.clone(),
            dir.clone(),
        );
        Fixture {
            runtime,
            service,
            engine,
            player,
            dir,
        }
    }

    impl Fixture {
        fn texts(&self) -> Vec<String> {
            self.engine.texts.lock().unwrap().clone()
        }

        fn played(&self) -> usize {
            self.player.played.lock().unwrap().len()
        }

        fn files(&self) -> usize {
            fs::read_dir(&self.dir).map_or(0, |entries| entries.count())
        }

        /// Espera hasta 5 s a que se cumpla `condition`.
        fn eventually(&self, what: &str, condition: impl Fn(&Self) -> bool) {
            for _ in 0..1000 {
                if condition(self) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("no se cumplió a tiempo: {what}");
        }

        fn close_gate(&self) -> Arc<Notify> {
            let gate = Arc::new(Notify::new());
            *self.engine.gate.lock().unwrap() = Some(Arc::clone(&gate));
            gate
        }

        fn open_gate(&self) {
            *self.engine.gate.lock().unwrap() = None;
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn speak_valida_el_texto_y_encola_una_frase_recortada() {
        let f = fixture("valida", 4);
        let handle = f.service.handle();
        assert_eq!(handle.speak("   "), Err(TtsError::Empty));
        let long = "a".repeat(syon_app::MAX_SPEECH_CHARS + 1);
        assert_eq!(
            handle.speak(&long),
            Err(TtsError::TooLong {
                max: syon_app::MAX_SPEECH_CHARS
            })
        );
        handle.speak("  hola  ").unwrap();
        f.eventually("suena la frase", |f| f.played() == 1);
        assert_eq!(f.texts(), vec!["hola".to_owned()]);
    }

    #[test]
    fn speak_and_wait_devuelve_error_si_falla_la_frase() {
        let f = fixture("espera-error", 4);
        f.engine.fail_first.store(true, Ordering::SeqCst);
        let handle = f.service.handle();
        let result = f.runtime.block_on(handle.speak_and_wait("hola"));
        assert!(matches!(result, Err(TtsError::Failed(_))));
    }

    #[test]
    fn con_la_cola_llena_se_descarta_lo_mas_antiguo_y_se_cuenta_sin_bloquear() {
        let f = fixture("llena", 2);
        let gate = f.close_gate();
        let handle = f.service.handle();
        handle.speak("A").unwrap();
        f.eventually("el trabajador toma A", |f| f.texts().len() == 1);
        // A está en curso; la cola admite dos frases más.
        for text in ["B", "C", "D", "E"] {
            handle.speak(text).unwrap();
        }
        assert_eq!(handle.queued(), 2);
        assert_eq!(handle.dropped(), 2);
        f.open_gate();
        gate.notify_one();
        f.eventually("suenan A, D y E", |f| f.played() == 3);
        assert_eq!(f.texts(), ["A", "D", "E"]);
    }

    #[test]
    fn un_fallo_del_motor_descarta_la_frase_y_sigue_con_la_siguiente() {
        let f = fixture("fallo", 4);
        f.engine.fail_first.store(true, Ordering::SeqCst);
        let handle = f.service.handle();
        handle.speak("A").unwrap();
        handle.speak("B").unwrap();
        f.eventually("el motor ve las dos frases", |f| f.texts().len() == 2);
        f.eventually("suena B", |f| f.played() == 1);
        assert_eq!(f.texts(), ["A", "B"]);
    }

    #[test]
    fn el_archivo_se_borra_al_sonar_y_tambien_si_falla_la_reproduccion() {
        let f = fixture("borrado", 4);
        let handle = f.service.handle();
        handle.speak("A").unwrap();
        f.eventually("suena A", |f| f.played() == 1);
        f.eventually("se borra el archivo de A", |f| f.files() == 0);
        f.player.fail.store(true, Ordering::SeqCst);
        handle.speak("B").unwrap();
        f.eventually("falla B", |f| f.played() == 2);
        f.eventually("se borra el archivo de B", |f| f.files() == 0);
        assert_eq!(*f.player.played.lock().unwrap(), [true, true]);
    }

    #[test]
    fn la_senal_de_voz_vale_verdadero_solo_mientras_se_dice_una_frase() {
        let f = fixture("speaking", 8);
        let speaking = f.service.speaking();
        assert!(!*speaking.borrow());
        let gate = f.close_gate();
        f.service.handle().speak("A").unwrap();
        f.eventually("la voz está hablando", |_| *speaking.borrow());
        gate.notify_one();
        f.eventually("suena la frase", |f| f.played() == 1);
        f.eventually("la voz calla", |_| !*speaking.borrow());
    }

    #[test]
    fn stop_vacia_la_cola_y_corta_la_frase_en_curso() {
        let f = fixture("stop", 8);
        let _gate = f.close_gate();
        let handle = f.service.handle();
        handle.speak("A").unwrap();
        f.eventually("el trabajador toma A", |f| f.texts().len() == 1);
        handle.speak("B").unwrap();
        handle.speak("C").unwrap();
        assert_eq!(handle.queued(), 2);
        handle.stop();
        assert_eq!(handle.queued(), 0);
        f.eventually("se corta la síntesis de A", |f| {
            f.engine.cut.load(Ordering::SeqCst)
        });
        // Lo que se diga después suena, y B y C no vuelven.
        f.open_gate();
        handle.speak("D").unwrap();
        f.eventually("suena D", |f| f.played() == 1);
        assert_eq!(f.texts(), ["A", "D"]);
    }

    #[test]
    fn el_mensaje_de_fallo_no_lleva_la_frase() {
        let synthesis = Failure::Synthesis(TtsError::Failed("salida 1".into())).message();
        assert_eq!(synthesis, "no se pudo sintetizar la voz: salida 1");
        let playback = Failure::Playback(PlayError::NoDevice).message();
        assert!(
            playback.starts_with("no se pudo reproducir la voz"),
            "{playback}"
        );
    }

    #[test]
    fn el_aviso_repetido_deja_pasar_el_primero_y_cuenta_los_callados() {
        let mut throttle = Throttle::new(Duration::from_secs(10));
        let start = Instant::now();
        assert_eq!(throttle.allow(start), Some(0));
        assert_eq!(throttle.allow(start + Duration::from_secs(1)), None);
        assert_eq!(throttle.allow(start + Duration::from_secs(2)), None);
        assert_eq!(throttle.allow(start + Duration::from_secs(11)), Some(2));
        assert_eq!(throttle.allow(start + Duration::from_secs(12)), None);
    }

    fn chat_event(platform: Platform, name: &str, is_self: Option<bool>, text: &str) -> Event {
        Event {
            platform,
            received_at: Timestamp::from_unix_ms(1),
            kind: EventKind::Chat(ChatMessage {
                id: MessageId::new("m-1"),
                author: User::new(name),
                author_id: Some("42".into()),
                roles: ChatRoles::default(),
                is_self,
                text: text.into(),
                emotes: Vec::new(),
                color: None,
            }),
        }
    }

    fn other(text: &str) -> Event {
        chat_event(Platform::Twitch, "ana", Some(false), text)
    }

    fn tts_with(change: impl FnOnce(&mut TtsSettings)) -> TtsSettings {
        let mut settings = TtsSettings::default();
        change(&mut settings);
        settings
    }

    fn chat_with(change: impl FnOnce(&mut ChatSettings)) -> ChatSettings {
        let mut settings = ChatSettings::default();
        change(&mut settings);
        settings
    }

    fn speech(event: &Event) -> Option<String> {
        chat_speech(&TtsSettings::default(), &ChatSettings::default(), event)
    }

    #[test]
    fn solo_se_lee_el_chat_de_otras_personas() {
        assert_eq!(speech(&other("hola")), Some("hola".to_owned()));
        // Propio, o de procedencia desconocida: no se lee.
        let own = chat_event(Platform::Twitch, "yo", Some(true), "hola");
        assert_eq!(speech(&own), None);
        let unknown = chat_event(Platform::Twitch, "alguien", None, "hola");
        assert_eq!(speech(&unknown), None);
        // Lo que no es chat tampoco.
        let followed = Event {
            platform: Platform::Twitch,
            received_at: Timestamp::from_unix_ms(1),
            kind: EventKind::Unknown {
                name: "OtroEvento".into(),
            },
        };
        assert_eq!(speech(&followed), None);
    }

    #[test]
    fn plataformas_rol_minimo_y_usuarios_ignorados_se_aplican() {
        let chat = ChatSettings::default();
        let tts = tts_with(|t| t.platforms = vec![Platform::Kick]);
        assert_eq!(chat_speech(&tts, &chat, &other("hola")), None);
        let kick = chat_event(Platform::Kick, "ana", Some(false), "hola");
        assert_eq!(chat_speech(&tts, &chat, &kick), Some("hola".to_owned()));

        let tts = tts_with(|t| t.min_role = MinimumChatRole::Moderator);
        assert_eq!(chat_speech(&tts, &chat, &other("hola")), None);
        let mut moderator = other("hola");
        if let EventKind::Chat(message) = &mut moderator.kind {
            message.roles.moderator = true;
        }
        assert_eq!(
            chat_speech(&tts, &chat, &moderator),
            Some("hola".to_owned())
        );

        let mut tts = tts_with(|t| {
            t.ignored_users = vec![ChatUserFilter {
                author_id: None,
                name: Some("ANA".into()),
            }];
        });
        assert_eq!(chat_speech(&tts, &chat, &other("hola")), None);
        tts.ignored_users = vec![ChatUserFilter {
            author_id: Some("42".into()),
            name: None,
        }];
        assert_eq!(chat_speech(&tts, &chat, &other("hola")), None);
        let stranger = chat_event(Platform::Twitch, "luis", Some(false), "hola");
        let mut stranger = stranger;
        if let EventKind::Chat(message) = &mut stranger.kind {
            message.author_id = Some("7".into());
        }
        assert_eq!(chat_speech(&tts, &chat, &stranger), Some("hola".to_owned()));
    }

    #[test]
    fn las_frases_bloqueadas_y_los_comandos_no_se_leen() {
        let tts = TtsSettings::default();
        let mut chat = chat_with(|c| c.blocked_phrases = vec!["spoiler".into()]);
        assert_eq!(
            chat_speech(&tts, &chat, &other("Un SPOILER del final")),
            None
        );
        assert_eq!(
            chat_speech(&tts, &chat, &other("sin eso")),
            Some("sin eso".to_owned())
        );
        // Un comando tiene su propio camino, también con espacios delante.
        assert_eq!(chat_speech(&tts, &chat, &other("!hola mundo")), None);
        assert_eq!(chat_speech(&tts, &chat, &other("  !hola")), None);
        // Sin prefijo configurado no se descarta todo.
        chat.prefix = String::new();
        assert_eq!(
            chat_speech(&tts, &chat, &other("!hola")),
            Some("!hola".to_owned())
        );
    }

    #[test]
    fn la_limpieza_cambia_los_enlaces_quita_guiones_y_descarta_lo_que_no_se_lee() {
        let read = |text: &str| speech(&other(text));
        assert_eq!(
            read("mira https://x.com/a y www.foo.com ya"),
            Some("mira enlace y enlace ya".to_owned())
        );
        // Varios enlaces seguidos suenan como uno.
        assert_eq!(
            read("http://a.com https://b.com"),
            Some("enlace".to_owned())
        );
        assert_eq!(read("--help me"), Some("help me".to_owned()));
        assert_eq!(read("- - hola"), Some("hola".to_owned()));
        assert_eq!(
            read("una\nlinea\ty   dos"),
            Some("una linea y dos".to_owned())
        );
        assert_eq!(read("🔥🔥 !!! ---"), None);
        assert_eq!(read("   "), None);
    }

    #[test]
    fn el_recorte_cuenta_caracteres_no_bytes() {
        let mut tts = tts_with(|t| t.max_chars = 3);
        let chat = ChatSettings::default();
        assert_eq!(
            chat_speech(&tts, &chat, &other("ñandú ñandú")),
            Some("ñan".to_owned())
        );
        // El recorte no deja un espacio al final.
        assert_eq!(
            chat_speech(&tts, &chat, &other("ab cd")),
            Some("ab".to_owned())
        );
        // El tope del puerto manda aunque el ajuste lo supere.
        tts.max_chars = 10_000;
        let long = "a".repeat(syon_app::MAX_SPEECH_CHARS + 50);
        let spoken = chat_speech(&tts, &chat, &other(&long)).unwrap();
        assert_eq!(spoken.chars().count(), syon_app::MAX_SPEECH_CHARS);
        assert!(SpeechText::new(&spoken).is_ok());
    }

    #[test]
    fn el_autor_se_antepone_solo_si_se_pide_y_se_limpia_como_el_texto() {
        let tts = tts_with(|t| t.read_author = true);
        let chat = ChatSettings::default();
        assert_eq!(
            chat_speech(&tts, &chat, &other("hola")),
            Some("ana dice: hola".to_owned())
        );
        let hostile = chat_event(Platform::Twitch, "-x", Some(false), "hola");
        assert_eq!(
            chat_speech(&tts, &chat, &hostile),
            Some("x dice: hola".to_owned())
        );
        // Un nombre sin letras ni números no se lee.
        let symbols = chat_event(Platform::Twitch, "★★", Some(false), "hola");
        assert_eq!(chat_speech(&tts, &chat, &symbols), Some("hola".to_owned()));
        // Un nombre larguísimo se recorta.
        let long = chat_event(Platform::Twitch, &"n".repeat(100), Some(false), "hola");
        let spoken = chat_speech(&tts, &chat, &long).unwrap();
        assert_eq!(
            spoken,
            format!("{} dice: hola", "n".repeat(MAX_AUTHOR_CHARS))
        );
    }

    #[test]
    fn el_consumidor_lee_solo_el_chat_que_pasa_el_filtro() {
        let mut f = fixture("chat", 8);
        let bus = EventBus::new();
        let tts = watch::channel(tts_with(|t| t.read_chat = true)).1;
        let chat = watch::channel(ChatSettings::default()).1;
        f.service.read_chat(
            f.runtime.handle(),
            &bus,
            tts,
            chat,
            SenderRegistry::default(),
        );
        bus.publish(chat_event(Platform::Twitch, "yo", Some(true), "propio"));
        bus.publish(other("!comando"));
        bus.publish(other("🔥🔥"));
        bus.publish(other("hola"));
        f.eventually("se lee el mensaje que pasa el filtro", |f| f.played() == 1);
        assert_eq!(f.texts(), ["hola"]);
    }

    #[test]
    fn con_read_own_messages_se_lee_lo_propio_pero_nunca_lo_desconocido() {
        let on = tts_with(|t| t.read_own_messages = true);
        let chat = ChatSettings::default();
        let own = chat_event(Platform::Twitch, "yo", Some(true), "hola");
        assert_eq!(chat_speech(&on, &chat, &own), Some("hola".to_owned()));
        let unknown = chat_event(Platform::Twitch, "alguien", None, "hola");
        assert_eq!(chat_speech(&on, &chat, &unknown), None);
        assert_eq!(
            chat_speech(&on, &chat, &other("hola")),
            Some("hola".to_owned())
        );
        // Sin el ajuste, lo propio no se lee, como siempre.
        assert_eq!(speech(&own), None);
        // Los demás filtros valen también para lo propio.
        let blocked = chat_with(|c| c.blocked_phrases = vec!["secreto".to_owned()]);
        let secret = chat_event(Platform::Twitch, "yo", Some(true), "es secreto");
        assert_eq!(chat_speech(&on, &blocked, &secret), None);
        let command = chat_event(Platform::Twitch, "yo", Some(true), "!muertes");
        assert_eq!(chat_speech(&on, &chat, &command), None);
        let only_kick = tts_with(|t| {
            t.read_own_messages = true;
            t.platforms = vec![Platform::Kick];
        });
        assert_eq!(chat_speech(&only_kick, &chat, &own), None);
    }

    #[test]
    fn lo_que_syon_envio_no_se_lee_aunque_se_lean_los_propios() {
        let on = tts_with(|t| t.read_own_messages = true);
        let chat = ChatSettings::default();
        let sent = SenderRegistry::default();
        sent.expect_echo(Platform::Twitch, "Muertes: 3", Instant::now());

        let echo = chat_event(Platform::Twitch, "yo", Some(true), "Muertes: 3");
        assert_eq!(
            speech_for(&on, &chat, &echo, &sent),
            None,
            "es el eco de SYON"
        );
        // El eco se consume: la misma frase escrita después por quien administra el canal sí se lee.
        assert_eq!(
            speech_for(&on, &chat, &echo, &sent),
            Some("Muertes: 3".to_owned())
        );
        let typed = chat_event(Platform::Twitch, "yo", Some(true), "hola a todos");
        assert_eq!(
            speech_for(&on, &chat, &typed, &sent),
            Some("hola a todos".to_owned())
        );
    }

    #[test]
    fn sin_read_own_messages_el_registro_de_ecos_no_se_toca() {
        let off = TtsSettings::default();
        let chat = ChatSettings::default();
        let sent = SenderRegistry::default();
        sent.expect_echo(Platform::Twitch, "hola", Instant::now());
        let own = chat_event(Platform::Twitch, "yo", Some(true), "hola");
        assert_eq!(speech_for(&off, &chat, &own, &sent), None);
        assert_eq!(sent.echoes_len(), 1, "no consumió nada");
    }

    #[test]
    fn el_consumidor_lee_lo_que_escribe_el_dueno_y_no_el_eco_de_syon() {
        let mut f = fixture("propios", 8);
        let bus = EventBus::new();
        let tts = watch::channel(tts_with(|t| {
            t.read_chat = true;
            t.read_own_messages = true;
        }))
        .1;
        let chat = watch::channel(ChatSettings::default()).1;
        let sent = SenderRegistry::default();
        sent.expect_echo(Platform::Twitch, "respuesta de SYON", Instant::now());
        f.service
            .read_chat(f.runtime.handle(), &bus, tts, chat, sent);
        bus.publish(chat_event(
            Platform::Twitch,
            "yo",
            Some(true),
            "respuesta de SYON",
        ));
        bus.publish(chat_event(
            Platform::Twitch,
            "yo",
            Some(true),
            "lo escribí yo",
        ));
        bus.publish(other("hola"));
        f.eventually("se leen los dos mensajes que no son eco", |f| {
            f.played() == 2
        });
        assert_eq!(f.texts(), ["lo escribí yo", "hola"]);
    }

    fn with_emote(text: &str, emote: &str) -> Event {
        let mut event = other(text);
        if let EventKind::Chat(message) = &mut event.kind {
            let start = text.find(emote).unwrap();
            message.emotes.push(ChatEmote {
                id: "1".to_owned(),
                text: emote.to_owned(),
                start,
                end: start + emote.len(),
            });
        }
        event
    }

    #[test]
    fn los_emotes_no_se_leen_ni_las_marcas_de_kick() {
        assert_eq!(
            speech(&with_emote("hola Kappa amigos", "Kappa")),
            Some("hola amigos".to_owned())
        );
        assert_eq!(
            speech(&with_emote(
                "ya llegué [emote:37226:KEKW] jaja",
                "[emote:37226:KEKW]"
            )),
            Some("ya llegué jaja".to_owned())
        );
        // Un mensaje de solo emotes no se lee.
        assert_eq!(speech(&with_emote("Kappa", "Kappa")), None);
        assert_eq!(speech(&with_emote("[emote:1:Pog]", "[emote:1:Pog]")), None);
        // Un texto con la palabra del emote pero sin la marca del emote sí se lee.
        assert_eq!(speech(&other("Kappa")), Some("Kappa".to_owned()));
    }

    #[test]
    fn un_emote_con_desplazamientos_invalidos_se_ignora_sin_fallar() {
        let emote = |start, end| ChatEmote {
            id: "1".to_owned(),
            text: "x".to_owned(),
            start,
            end,
        };
        let text = "é Kappa";
        assert_eq!(without_emotes(text, &[emote(1, 3)]), text, "parte la «é»");
        assert_eq!(
            without_emotes(text, &[emote(3, 99)]),
            text,
            "fuera del texto"
        );
        assert_eq!(without_emotes(text, &[emote(5, 3)]), text, "al revés");
        assert_eq!(
            without_emotes("a Kappa b", &[emote(2, 7), emote(4, 6)]),
            "a   b",
            "el solapado se ignora"
        );
    }

    #[test]
    fn reproduce_por_fragmentos_en_orden_y_borra_los_temporales() {
        struct ChunkedEngine {
            synthesized: Mutex<Vec<String>>,
        }

        impl TtsEngine for ChunkedEngine {
            fn synthesize<'a>(
                &'a self,
                text: &'a SpeechText,
                out_dir: &'a Path,
            ) -> SynthFuture<'a> {
                self.synthesized
                    .lock()
                    .unwrap()
                    .push(text.as_str().to_owned());
                let name = format!("chunk-{}.wav", self.synthesized.lock().unwrap().len());
                let path = out_dir.join(name);
                let _ = fs::create_dir_all(out_dir);
                let _ = fs::write(&path, text.as_str().as_bytes());
                Box::pin(async move { Ok(AudioClip { path }) })
            }

            fn split_for_streaming(&self, text: &SpeechText) -> Vec<SpeechText> {
                text.as_str()
                    .split('|')
                    .filter_map(|part| SpeechText::new(part).ok())
                    .collect()
            }
        }

        struct RecordingPlayer {
            played: Mutex<Vec<String>>,
        }

        impl AudioPlayer for RecordingPlayer {
            fn play<'a>(&'a self, clip: &'a AudioClip) -> PlayFuture<'a> {
                let content = fs::read_to_string(&clip.path).unwrap_or_default();
                self.played.lock().unwrap().push(content);
                Box::pin(async { Ok(()) })
            }
        }

        let dir = std::env::temp_dir().join(format!("syon-tts-chunked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let engine = Arc::new(ChunkedEngine {
            synthesized: Mutex::new(Vec::new()),
        });
        let player = Arc::new(RecordingPlayer {
            played: Mutex::new(Vec::new()),
        });
        let service = TtsService::start(
            runtime.handle(),
            4,
            Arc::clone(&engine) as Arc<dyn TtsEngine>,
            Arc::clone(&player) as Arc<dyn AudioPlayer>,
            dir.clone(),
        );
        runtime
            .block_on(service.handle().speak_and_wait("uno | dos | tres"))
            .unwrap();
        assert_eq!(*engine.synthesized.lock().unwrap(), ["uno", "dos", "tres"]);
        assert_eq!(*player.played.lock().unwrap(), ["uno", "dos", "tres"]);
        let remaining = fs::read_dir(&dir).map_or(0, |entries| entries.count());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(remaining, 0);
    }

    #[test]
    fn solo_la_prueba_de_voz_pide_una_voz_concreta() {
        let fixture = fixture("prueba-de-voz", 4);
        let handle = fixture.service.handle();
        handle.speak("normal").unwrap();
        handle.preview("prueba", 12).unwrap();
        fixture.eventually("suenan las dos", |f| f.played() == 2);
        assert_eq!(*fixture.engine.voices.lock().unwrap(), [12]);
    }
}
