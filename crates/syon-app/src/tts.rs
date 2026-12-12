use std::{
    error::Error,
    fmt,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

/// Longitud máxima, en caracteres, de un texto que se sintetiza. Es el tope del puerto; el ajuste
/// `max_chars` del usuario no puede superarlo.
pub const MAX_SPEECH_CHARS: usize = 2000;

/// Texto ya preparado para sintetizar: sin espacios sobrantes, no vacío y de
/// [`MAX_SPEECH_CHARS`] caracteres como máximo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechText(String);

impl SpeechText {
    /// Recorta los espacios de los extremos y valida que el texto no quede vacío ni supere el
    /// máximo de caracteres (se cuentan caracteres, no bytes).
    pub fn new(text: &str) -> Result<Self, TtsError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(TtsError::Empty);
        }
        if trimmed.chars().count() > MAX_SPEECH_CHARS {
            return Err(TtsError::TooLong {
                max: MAX_SPEECH_CHARS,
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Texto validado listo para sintetizar.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Audio sintetizado: un archivo WAV temporal que el reproductor lee y que quien lo recibe del
/// motor debe borrar cuando termine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioClip {
    /// Ruta del archivo WAV.
    pub path: PathBuf,
}

/// Motivo por el que no se pudo sintetizar un texto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtsError {
    /// El texto quedó vacío tras recortar espacios.
    Empty,
    /// El texto supera el límite de caracteres permitido.
    TooLong {
        /// Máximo de caracteres admitido.
        max: usize,
    },
    /// Falta el programa o el modelo, o no se pudo lanzar el programa.
    NotAvailable,
    /// El programa no terminó dentro del plazo.
    Timeout,
    /// El programa terminó con error u ocurrió otro fallo. Nunca contiene el texto leído.
    Failed(String),
}

impl fmt::Display for TtsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("el texto está vacío"),
            Self::TooLong { max } => write!(f, "el texto supera el máximo de {max} caracteres"),
            Self::NotAvailable => f.write_str("el motor de voz no está disponible"),
            Self::Timeout => f.write_str("el motor de voz tardó demasiado"),
            Self::Failed(detail) => write!(f, "no se pudo sintetizar la voz: {detail}"),
        }
    }
}

impl Error for TtsError {}

/// Motivo por el que no se pudo reproducir un audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayError {
    /// No hay dispositivo de salida de audio.
    NoDevice,
    /// El archivo no se pudo leer o decodificar como WAV.
    Decode,
    /// Otro fallo de reproducción, sin el texto leído.
    Failed(String),
}

impl fmt::Display for PlayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDevice => f.write_str("no hay dispositivo de salida de audio"),
            Self::Decode => f.write_str("no se pudo leer el audio"),
            Self::Failed(detail) => write!(f, "no se pudo reproducir el audio: {detail}"),
        }
    }
}

impl Error for PlayError {}

/// Futuro en caja que devuelve [`TtsEngine::synthesize`] para que el trait sea un objeto.
pub type SynthFuture<'a> = Pin<Box<dyn Future<Output = Result<AudioClip, TtsError>> + Send + 'a>>;

/// Puerto de síntesis de voz: convierte un texto en un archivo WAV.
///
/// La voz elegida y la velocidad son ajustes del adaptador; solo una prueba de voz pide otra por llamada.
pub trait TtsEngine: Send + Sync {
    /// Sintetiza `text` en un WAV dentro de `out_dir`. Quien recibe el [`AudioClip`] borra el
    /// archivo al terminar.
    fn synthesize<'a>(&'a self, text: &'a SpeechText, out_dir: &'a Path) -> SynthFuture<'a>;

    /// Como [`TtsEngine::synthesize`], con la voz `voice` en lugar de la elegida: sirve para oír una voz sin
    /// guardarla. Un motor con una sola voz usa la suya.
    fn synthesize_with_voice<'a>(
        &'a self,
        voice: u32,
        text: &'a SpeechText,
        out_dir: &'a Path,
    ) -> SynthFuture<'a> {
        let _ = voice;
        self.synthesize(text, out_dir)
    }

    /// Divide un texto en fragmentos para sintetizarlos y reproducirlos en orden. Por defecto
    /// devuelve el texto completo como un único fragmento.
    fn split_for_streaming(&self, text: &SpeechText) -> Vec<SpeechText> {
        vec![text.clone()]
    }
}

/// Futuro en caja que devuelve [`AudioPlayer::play`] para que el trait sea un objeto.
pub type PlayFuture<'a> = Pin<Box<dyn Future<Output = Result<(), PlayError>> + Send + 'a>>;

/// Puerto de reproducción de audio.
pub trait AudioPlayer: Send + Sync {
    /// Reproduce el audio y vuelve cuando termina de sonar. No borra el archivo.
    fn play<'a>(&'a self, clip: &'a AudioClip) -> PlayFuture<'a>;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeEngine;

    impl TtsEngine for FakeEngine {
        fn synthesize<'a>(&'a self, _text: &'a SpeechText, out_dir: &'a Path) -> SynthFuture<'a> {
            let path = out_dir.join("fake.wav");
            Box::pin(async move { Ok(AudioClip { path }) })
        }
    }

    struct FakePlayer;

    impl AudioPlayer for FakePlayer {
        fn play<'a>(&'a self, _clip: &'a AudioClip) -> PlayFuture<'a> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn recorta_espacios_y_acepta_texto_valido() {
        let text = SpeechText::new("  hola chat \n").unwrap();
        assert_eq!(text.as_str(), "hola chat");
    }

    #[test]
    fn rechaza_texto_vacio_o_solo_espacios() {
        assert_eq!(SpeechText::new(""), Err(TtsError::Empty));
        assert_eq!(SpeechText::new(" \t\n "), Err(TtsError::Empty));
    }

    #[test]
    fn cuenta_caracteres_y_no_bytes_en_el_limite() {
        let exact = "á".repeat(MAX_SPEECH_CHARS);
        assert!(exact.len() > MAX_SPEECH_CHARS);
        assert_eq!(SpeechText::new(&exact).unwrap().as_str(), exact);

        let too_long = "á".repeat(MAX_SPEECH_CHARS + 1);
        assert_eq!(
            SpeechText::new(&too_long),
            Err(TtsError::TooLong {
                max: MAX_SPEECH_CHARS
            })
        );
    }

    #[test]
    fn los_errores_se_muestran_en_espanol_sin_texto_leido() {
        assert_eq!(TtsError::Empty.to_string(), "el texto está vacío");
        assert_eq!(
            TtsError::TooLong { max: 500 }.to_string(),
            "el texto supera el máximo de 500 caracteres"
        );
        assert_eq!(
            TtsError::NotAvailable.to_string(),
            "el motor de voz no está disponible"
        );
        assert_eq!(
            TtsError::Timeout.to_string(),
            "el motor de voz tardó demasiado"
        );
        assert_eq!(
            TtsError::Failed("código 1".into()).to_string(),
            "no se pudo sintetizar la voz: código 1"
        );
        assert_eq!(
            PlayError::NoDevice.to_string(),
            "no hay dispositivo de salida de audio"
        );
        assert_eq!(PlayError::Decode.to_string(), "no se pudo leer el audio");
        assert_eq!(
            PlayError::Failed("x".into()).to_string(),
            "no se pudo reproducir el audio: x"
        );
    }

    #[test]
    fn los_puertos_funcionan_como_trait_objects() {
        let engine: Box<dyn TtsEngine> = Box::new(FakeEngine);
        let player: Box<dyn AudioPlayer> = Box::new(FakePlayer);
        let text = SpeechText::new("hola").unwrap();
        let _synth = engine.synthesize(&text, Path::new("cache"));
        let clip = AudioClip {
            path: PathBuf::from("a.wav"),
        };
        let _play = player.play(&clip);
    }
}
