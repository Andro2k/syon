use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig,
    OfflineTtsSupertonicModelConfig,
};
use syon_app::{AudioClip, SpeechText, SynthFuture, TtsEngine, TtsError, TtsSupertonicSettings};

use crate::{text, voices::VoiceLibrary};

/// Archivos que debe traer la carpeta del modelo. Si falta uno, el motor no está disponible.
pub const MODEL_FILES: [&str; 7] = [
    "duration_predictor.int8.onnx",
    "text_encoder.int8.onnx",
    "vector_estimator.int8.onnx",
    "vocoder.int8.onnx",
    "tts.json",
    "unicode_indexer.bin",
    "voice.bin",
];

const NORMAL_SPEED: f32 = 1.0;
/// Idioma que se pide al modelo, que lo recibe en `GenerationConfig::extra`.
const LANGUAGE: &str = "es";
/// Largo máximo, en caracteres, de lo que se sintetiza en una sola llamada.
const MAX_CHUNK_CHARS: usize = 150;
/// Silencio entre dos frases, en segundos. Provisional: el autor lo afina al oír el resultado.
const PAUSE_SECONDS: f32 = 0.25;
/// Plazo por defecto de una síntesis, igual al de `[tts] timeout_seconds`.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// Motor Supertonic-3 integrado mediante Sherpa-ONNX.
///
/// Carga el modelo una sola vez al construir el adaptador y lo reutiliza para todos los mensajes.
/// Sintetiza frase a frase para poder cancelar y respetar el plazo. No usa un programa externo ni
/// rutas descubiertas en `PATH`.
pub struct SupertonicEngine {
    model: Arc<Model>,
    speed: f32,
    steps: i32,
    timeout: Duration,
}

/// El modelo cargado y con qué estado de las voces se cargó. Descargar o quitar una voz obliga a cargarlo de nuevo,
/// porque `sherpa-onnx` solo lee las voces al crearlo.
struct Model {
    dir: PathBuf,
    voices: VoiceLibrary,
    loaded: Mutex<(u64, Arc<OfflineTts>)>,
}

impl Model {
    /// El modelo al día con las voces descargadas. Bloquea mientras carga.
    fn current(&self) -> Result<Arc<OfflineTts>, TtsError> {
        let mut loaded = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        let generation = self.voices.generation();
        if loaded.0 != generation {
            *loaded = (generation, Arc::new(load(&self.dir, &self.voices)?));
        }
        Ok(Arc::clone(&loaded.1))
    }
}

fn load(model_dir: &Path, voices: &VoiceLibrary) -> Result<OfflineTts, TtsError> {
    let file = |name: &str| Some(model_dir.join(name).to_string_lossy().into_owned());
    let voice_style = voices.voice_file(&model_dir.join("voice.bin"));
    let config = OfflineTtsConfig {
        model: OfflineTtsModelConfig {
            supertonic: OfflineTtsSupertonicModelConfig {
                duration_predictor: file("duration_predictor.int8.onnx"),
                text_encoder: file("text_encoder.int8.onnx"),
                vector_estimator: file("vector_estimator.int8.onnx"),
                vocoder: file("vocoder.int8.onnx"),
                tts_json: file("tts.json"),
                unicode_indexer: file("unicode_indexer.bin"),
                voice_style: Some(voice_style.to_string_lossy().into_owned()),
            },
            num_threads: default_num_threads(),
            debug: false,
            provider: Some("cpu".to_owned()),
            ..Default::default()
        },
        ..Default::default()
    };
    OfflineTts::create(&config).ok_or(TtsError::NotAvailable)
}

/// Avisa a la tarea de síntesis de que nadie espera su resultado: se activa al soltar el future
/// (la cola corta el mensaje) o al vencer el plazo.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Si la carpeta tiene los siete archivos que exige el modelo.
#[must_use]
pub fn is_model_complete(model_dir: &Path) -> bool {
    MODEL_FILES
        .iter()
        .all(|file| model_dir.join(file).is_file())
}

impl SupertonicEngine {
    /// Crea el motor en la carpeta de modelo administrada por SYON. Sin carpeta, con archivos que
    /// faltan o si el motor nativo no carga, devuelve `TtsError::NotAvailable`. La voz sale de `voices`, que
    /// puede cambiarla con el motor en marcha.
    pub fn new(
        settings: &TtsSupertonicSettings,
        model_dir: &Path,
        voices: VoiceLibrary,
    ) -> Result<Self, TtsError> {
        if !is_model_complete(model_dir) {
            return Err(TtsError::NotAvailable);
        }
        let generation = voices.generation();
        let tts = load(model_dir, &voices)?;
        let (speed, steps) = sanitize(settings);
        Ok(Self {
            model: Arc::new(Model {
                dir: model_dir.to_path_buf(),
                voices,
                loaded: Mutex::new((generation, Arc::new(tts))),
            }),
            speed,
            steps,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// Fija el plazo máximo de una síntesis (`[tts] timeout_seconds`), que cuenta para el mensaje
    /// entero.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl SupertonicEngine {
    async fn speak_as(
        &self,
        voice: u32,
        text: &SpeechText,
        out_dir: &Path,
    ) -> Result<AudioClip, TtsError> {
        // El motor nativo no admite bytes nulos en el texto.
        let text = text.as_str().replace('\0', " ");
        let out_dir = out_dir.to_path_buf();
        // Recargar tras descargar una voz no cuenta para el plazo de la frase.
        let model = Arc::clone(&self.model);
        let tts = tokio::task::spawn_blocking(move || model.current())
            .await
            .map_err(|_| TtsError::Failed("la carga de la voz terminó sin respuesta".into()))??;
        let params = Params {
            voice: i32::try_from(voice).unwrap_or(0),
            speed: self.speed,
            steps: self.steps,
        };
        let deadline = Instant::now() + self.timeout;
        let cancel = Arc::new(AtomicBool::new(false));
        // Si este future se suelta o vence el plazo, la tarea nativa se detiene antes de la
        // siguiente frase y borra lo que hubiera escrito.
        let _guard = CancelOnDrop(Arc::clone(&cancel));
        let task = tokio::task::spawn_blocking(move || {
            render(&tts, &text, &out_dir, params, deadline, &cancel)
        });
        match tokio::time::timeout(self.timeout, task).await {
            Ok(joined) => joined.map_err(|_| {
                TtsError::Failed("la tarea de síntesis terminó sin respuesta".into())
            })?,
            Err(_) => Err(TtsError::Timeout),
        }
    }
}

impl TtsEngine for SupertonicEngine {
    fn synthesize<'a>(&'a self, text: &'a SpeechText, out_dir: &'a Path) -> SynthFuture<'a> {
        Box::pin(self.speak_as(self.model.voices.selected(), text, out_dir))
    }

    fn synthesize_with_voice<'a>(
        &'a self,
        voice: u32,
        text: &'a SpeechText,
        out_dir: &'a Path,
    ) -> SynthFuture<'a> {
        Box::pin(self.speak_as(self.model.voices.usable(voice), text, out_dir))
    }

    fn split_for_streaming(&self, text: &SpeechText) -> Vec<SpeechText> {
        let clean = text.as_str().replace('\0', " ");
        text::split_chunks(&text::spell_integers(&clean), MAX_CHUNK_CHARS)
            .into_iter()
            .filter_map(|chunk| SpeechText::new(&chunk).ok())
            .collect()
    }
}

/// Hilos de CPU para ONNX Runtime: aprovecha hasta 6 hilos cuando están disponibles.
fn default_num_threads() -> i32 {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 6));
    i32::try_from(threads).unwrap_or(4)
}

/// Voz, velocidad y pasos ya validados.
#[derive(Clone, Copy)]
struct Params {
    voice: i32,
    speed: f32,
    steps: i32,
}

/// Velocidad y pasos validados: lo que esté fuera de rango vuelve a su valor por defecto. `syon-storage-toml` ya lo
/// rechaza al leer el archivo; esto protege a quien construya el motor con otros ajustes.
fn sanitize(settings: &TtsSupertonicSettings) -> (f32, i32) {
    let speed = if settings.speed.is_finite() && (0.5..=2.0).contains(&settings.speed) {
        settings.speed
    } else {
        NORMAL_SPEED
    };
    let steps = if (TtsSupertonicSettings::MIN_STEPS..=TtsSupertonicSettings::MAX_STEPS)
        .contains(&settings.steps)
    {
        settings.steps
    } else {
        TtsSupertonicSettings::DEFAULT_STEPS
    };
    (speed, i32::try_from(steps).unwrap_or(8))
}

/// La configuración de una llamada al motor, con el español pedido en `extra`.
fn generation_config(params: Params) -> GenerationConfig {
    GenerationConfig {
        sid: params.voice,
        speed: params.speed,
        num_steps: params.steps,
        extra: Some(HashMap::from([(
            "lang".to_owned(),
            serde_json::Value::String(LANGUAGE.to_owned()),
        )])),
        ..Default::default()
    }
}

/// Genera el audio de todo el mensaje y lo deja como WAV en `out_dir`. Sintetiza frase a frase,
/// comprobando la cancelación y el plazo entre llamadas, y escribe una sola vez en un archivo
/// `.part` que renombra al final: nadie ve un WAV a medias y, si se cancela, no deja nada.
fn render(
    tts: &OfflineTts,
    text: &str,
    out_dir: &Path,
    params: Params,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> Result<AudioClip, TtsError> {
    fs::create_dir_all(out_dir)
        .map_err(|_| TtsError::Failed("no se pudo crear la carpeta de audio".into()))?;
    let chunks = text::split_chunks(&text::spell_integers(text), MAX_CHUNK_CHARS);
    if chunks.is_empty() {
        return Err(TtsError::Failed("no hay nada que leer en el texto".into()));
    }
    let config = generation_config(params);
    let mut samples: Vec<f32> = Vec::new();
    let mut sample_rate = 0;
    for chunk in &chunks {
        check_alive(cancel, deadline)?;
        let flag = Arc::clone(cancel);
        let audio = tts.generate_with_config(
            chunk,
            &config,
            Some(move |_samples: &[f32], _progress: f32| !flag.load(Ordering::Relaxed)),
        );
        check_alive(cancel, deadline)?;
        let audio = audio.ok_or_else(|| TtsError::Failed("la síntesis no produjo audio".into()))?;
        if sample_rate == 0 {
            sample_rate = audio.sample_rate();
        }
        if !samples.is_empty() {
            samples.extend(silence(sample_rate));
        }
        samples.extend_from_slice(audio.samples());
    }
    if samples.is_empty() || sample_rate <= 0 {
        return Err(TtsError::Failed("la síntesis no produjo audio".into()));
    }
    let output = out_dir.join(unique_name());
    let part = output.with_extension("wav.part");
    if !sherpa_onnx::write(part.to_string_lossy().as_ref(), &samples, sample_rate) {
        let _ = fs::remove_file(&part);
        return Err(TtsError::Failed("no se pudo guardar el audio".into()));
    }
    commit(&part, &output, cancel)?;
    Ok(AudioClip { path: output })
}

/// Falla si ya nadie espera el audio o si venció el plazo del mensaje.
fn check_alive(cancel: &AtomicBool, deadline: Instant) -> Result<(), TtsError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(TtsError::Failed("síntesis cancelada".into()));
    }
    if Instant::now() >= deadline {
        return Err(TtsError::Timeout);
    }
    Ok(())
}

/// El silencio que separa dos frases.
fn silence(sample_rate: i32) -> impl Iterator<Item = f32> {
    let count = (PAUSE_SECONDS * sample_rate.max(0) as f32).round() as usize;
    std::iter::repeat_n(0.0, count)
}

/// Publica el archivo terminado, salvo que ya nadie lo espere.
fn commit(part: &Path, output: &Path, cancel: &AtomicBool) -> Result<(), TtsError> {
    if cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_file(part);
        return Err(TtsError::Failed("síntesis cancelada".into()));
    }
    fs::rename(part, output).map_err(|_| {
        let _ = fs::remove_file(part);
        TtsError::Failed("no se pudo guardar el audio".into())
    })
}

fn unique_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("tts-{}-{nanos:x}-{count}.wav", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: std::path::PathBuf,
    }

    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let count = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "syon-supertonic-integrado-{}-{count}-{name}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn model_dir(root: &TempDir) -> std::path::PathBuf {
        let dir = root.path.join("modelo");
        fs::create_dir_all(&dir).unwrap();
        for file in MODEL_FILES {
            fs::write(dir.join(file), b"integrado").unwrap();
        }
        dir
    }

    fn voices(root: &TempDir) -> VoiceLibrary {
        VoiceLibrary::new(
            root.path.join("voces"),
            TtsSupertonicSettings::DEFAULT_VOICE,
        )
    }

    #[test]
    fn constructor_rechaza_un_modelo_no_instalado() {
        let root = TempDir::new("modelo-no-instalado");
        let result = SupertonicEngine::new(
            &TtsSupertonicSettings::default(),
            &root.path.join("ausente"),
            voices(&root),
        );
        assert!(matches!(result, Err(TtsError::NotAvailable)));
    }

    #[test]
    fn constructor_rechaza_modelo_incompleto_con_cualquier_archivo_ausente() {
        for missing in MODEL_FILES {
            let root = TempDir::new("modelo-incompleto");
            let dir = model_dir(&root);
            assert!(is_model_complete(&dir));
            fs::remove_file(dir.join(missing)).unwrap();
            assert!(!is_model_complete(&dir), "{missing}");
            assert!(
                matches!(
                    SupertonicEngine::new(&TtsSupertonicSettings::default(), &dir, voices(&root)),
                    Err(TtsError::NotAvailable)
                ),
                "{missing}"
            );
        }
    }

    #[test]
    fn ajustes_fuera_de_rango_vuelven_a_su_valor_por_defecto() {
        let settings = |speed, steps| TtsSupertonicSettings {
            voice: 5,
            speed,
            steps,
        };
        assert_eq!(sanitize(&settings(2.0, 16)), (2.0, 16));
        assert_eq!(sanitize(&settings(0.5, 4)), (0.5, 4));
        assert_eq!(sanitize(&settings(0.4, 3)), (1.0, 8));
        assert_eq!(sanitize(&settings(2.1, 17)), (1.0, 8));
        assert_eq!(sanitize(&settings(f32::NAN, 8)).0, 1.0);
        assert_eq!(sanitize(&settings(f32::INFINITY, 8)).0, 1.0);
    }

    #[test]
    fn cada_llamada_pide_el_espanol_con_la_voz_la_velocidad_y_los_pasos() {
        let config = generation_config(Params {
            voice: 3,
            speed: 1.25,
            steps: 12,
        });
        assert_eq!(config.sid, 3);
        assert_eq!(config.speed, 1.25);
        assert_eq!(config.num_steps, 12);
        let extra = config.extra.expect("extra con el idioma");
        assert_eq!(extra.len(), 1);
        assert_eq!(extra["lang"], serde_json::Value::String("es".into()));
    }

    #[test]
    fn la_pausa_entre_frases_dura_lo_fijado() {
        assert_eq!(silence(44_100).count(), 11_025);
        assert!(silence(44_100).all(|sample| sample == 0.0));
        assert_eq!(silence(0).count(), 0);
    }

    #[test]
    fn check_alive_distingue_cancelacion_y_plazo() {
        let future = Instant::now() + Duration::from_secs(60);
        assert!(check_alive(&AtomicBool::new(false), future).is_ok());
        assert!(matches!(
            check_alive(&AtomicBool::new(true), future),
            Err(TtsError::Failed(_))
        ));
        assert!(matches!(
            check_alive(&AtomicBool::new(false), Instant::now()),
            Err(TtsError::Timeout)
        ));
    }

    #[test]
    fn cancel_on_drop_avisa_al_soltarse() {
        let flag = Arc::new(AtomicBool::new(false));
        drop(CancelOnDrop(Arc::clone(&flag)));
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn commit_publica_el_wav_y_quita_el_parcial() {
        let root = TempDir::new("commit");
        let part = root.path.join("a.wav.part");
        let output = root.path.join("a.wav");
        fs::write(&part, b"wav").unwrap();
        commit(&part, &output, &AtomicBool::new(false)).unwrap();
        assert!(output.is_file());
        assert!(!part.exists());
    }

    #[test]
    fn commit_cancelado_no_deja_archivos() {
        let root = TempDir::new("commit-cancelado");
        let part = root.path.join("a.wav.part");
        let output = root.path.join("a.wav");
        fs::write(&part, b"wav").unwrap();
        let result = commit(&part, &output, &AtomicBool::new(true));
        assert!(matches!(result, Err(TtsError::Failed(_))));
        assert!(!part.exists());
        assert!(!output.exists());
    }

    #[test]
    fn unique_name_genera_wav_en_la_carpeta() {
        let root = TempDir::new("nombre");
        let name = unique_name();
        assert!(name.starts_with("tts-"));
        assert_eq!(
            Path::new(&name).extension().and_then(|v| v.to_str()),
            Some("wav")
        );
        assert!(root.path.is_dir());
    }

    fn leftovers(dir: &Path, ext: &str) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().to_string_lossy().ends_with(ext))
            .count()
    }

    /// Prueba con el modelo real: `SYON_SUPERTONIC_MODEL_DIR=<carpeta> cargo test -p
    /// syon-tts-supertonic -- --ignored`. Comprueba el ciclo de archivos y que el audio dura algo
    /// razonable, no la calidad de la voz.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "necesita el modelo Supertonic-3 real"]
    async fn modelo_real_sintetiza_y_cancela_sin_dejar_archivos() {
        let Some(model) = std::env::var_os("SYON_SUPERTONIC_MODEL_DIR") else {
            return;
        };
        let root = TempDir::new("modelo-real");
        let engine = SupertonicEngine::new(
            &TtsSupertonicSettings::default(),
            Path::new(&model),
            voices(&root),
        )
        .unwrap();
        let text =
            SpeechText::new("Hola, esta es una prueba de voz. Tengo 1250 seguidores.").unwrap();

        let clip = engine
            .synthesize(&text, &root.path)
            .await
            .expect("el modelo real debe sintetizar");
        assert!(clip.path.is_file());
        assert!(
            fs::metadata(&clip.path).unwrap().len() > 44_100,
            "el WAV es demasiado corto"
        );
        assert_eq!(leftovers(&root.path, ".part"), 0);
        fs::remove_file(&clip.path).unwrap();

        // Un plazo imposible: devuelve Timeout y la tarea no deja ningún archivo al terminar.
        let engine = engine.with_timeout(Duration::from_millis(1));
        let result = engine.synthesize(&text, &root.path).await;
        assert!(matches!(result, Err(TtsError::Timeout)));
        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(leftovers(&root.path, ".wav"), 0);
        assert_eq!(leftovers(&root.path, ".part"), 0);
    }
}
