//! Voces de la síntesis: qué voces hay y cuáles están en este equipo ([ADR-0047](../../../docs/adr/0047-voces-descargables.md)).

/// Cómo suena una voz, para filtrar la lista.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceGender {
    /// Voz femenina.
    Female,
    /// Voz masculina.
    Male,
}

/// Una voz que se puede elegir o descargar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceEntry {
    /// Número que se guarda en `[tts.supertonic] voice`.
    pub id: u32,
    /// Nombre corto: `F1`…`M5` las del modelo, `P00`…`P39` las descargables.
    pub name: String,
    /// Femenina o masculina.
    pub gender: VoiceGender,
    /// Edad aparente que estimó quien publicó la voz; las del modelo no la traen.
    pub age: Option<u8>,
    /// Si la trae el modelo; si no, se descarga.
    pub built_in: bool,
    /// Si se puede usar ya, sin descargar nada.
    pub installed: bool,
}
