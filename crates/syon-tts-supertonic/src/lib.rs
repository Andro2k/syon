//! Adaptador de síntesis de voz de SYON: Supertonic-3 integrado en el proceso con `sherpa-onnx`
//! ([ADR-0030](../../../docs/adr/0030-supertonic-3-sustituye-a-kokoro.md) y
//! [diseño 012](../../../docs/designs/012-tts-supertonic-3.md)). Implementa el puerto `TtsEngine`
//! de `syon-app`; no reproduce el audio.

#![warn(missing_docs)]

mod catalog;
mod engine;
mod text;
mod voices;

pub use engine::{MODEL_FILES, SupertonicEngine, is_model_complete};
pub use voices::{VoiceError, VoiceLibrary};
