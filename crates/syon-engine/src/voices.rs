//! Las voces que ve la interfaz: la lista, la descarga y la baja (ADR-0047). La voz elegida se guarda con
//! [`crate::Engine::save_voice`] y se prueba con [`crate::Engine::preview_voice`].

use syon_app::VoiceEntry;
use syon_tts_supertonic::VoiceLibrary;
use tokio::runtime::Handle;

/// Acceso a las voces desde un hilo que no corre en el runtime asíncrono. Es barato de clonar.
#[derive(Clone)]
pub struct Voices {
    library: VoiceLibrary,
    runtime: Handle,
}

impl Voices {
    pub(crate) fn new(library: VoiceLibrary, runtime: Handle) -> Self {
        Self { library, runtime }
    }

    /// Las voces del modelo y las descargables, con las que ya están en disco.
    #[must_use]
    pub fn entries(&self) -> Vec<VoiceEntry> {
        self.library.entries()
    }

    /// Descarga una voz y espera a que termine. Bloquea el hilo: nunca desde el de dibujo.
    pub fn download_blocking(&self, voice: u32) -> Result<(), String> {
        self.runtime
            .block_on(self.library.download(voice))
            .map_err(|error| error.to_string())
    }

    /// Borra una voz descargada.
    pub fn remove(&self, voice: u32) -> Result<(), String> {
        self.library
            .remove(voice)
            .map_err(|error| error.to_string())
    }
}
