//! Voces de Supertonic-3: las diez del modelo y las descargables (ADR-0047).
//!
//! `sherpa-onnx` lee las voces de un solo `voice.bin`, al cargar el modelo: una cabecera de seis `i64` (las
//! dimensiones de `style_ttl` y de `style_dp`) y después los `f32` de cada tensor, voz tras voz. Para usar una voz
//! descargada, [`VoiceLibrary`] escribe un banco con las cincuenta, donde la posición es el número de voz; el hueco de
//! una voz sin descargar repite la voz por defecto. Un archivo mal formado hace que la biblioteca nativa termine el
//! proceso, por eso todo se valida antes de escribirlo.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use sha2::{Digest, Sha256};
use syon_app::{TtsSupertonicSettings, VoiceEntry, VoiceGender};

use crate::catalog::{PACKS, Pack, REVISION};

/// Voces que trae el modelo, en el orden de su `voice.bin`: `F1`…`F5` y `M1`…`M5`.
const BUILT_IN: u32 = 10;
/// Voces del banco: las del modelo y las descargables.
const BANK_VOICES: usize = BUILT_IN as usize + PACKS.len();
/// Valores por voz de `style_ttl` (50 × 256).
const TTL: usize = 50 * 256;
/// Valores por voz de `style_dp` (8 × 16).
const DP: usize = 8 * 16;
const HEADER: usize = 6 * 8;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const BASE_URL: &str = "https://raw.githubusercontent.com/franciscocarloserra/supertonic-voicelab";

/// Por qué no se pudo descargar o quitar una voz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceError {
    /// El número no corresponde a una voz descargable.
    Unknown,
    /// No se pudo descargar.
    Download(String),
    /// Lo descargado no es la voz fijada en el catálogo.
    Corrupt,
    /// No se pudo escribir o borrar en disco.
    Disk(String),
}

impl std::fmt::Display for VoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => f.write_str("esa voz no se puede descargar ni quitar"),
            Self::Download(reason) => write!(f, "no se pudo descargar la voz: {reason}"),
            Self::Corrupt => {
                f.write_str("el archivo descargado no coincide con la voz del catálogo")
            }
            Self::Disk(reason) => write!(f, "no se pudo guardar la voz: {reason}"),
        }
    }
}

impl std::error::Error for VoiceError {}

/// La carpeta de las voces descargadas y la voz elegida. Es barata de clonar: las copias comparten la elección, así
/// que el motor en marcha se entera de un cambio sin reiniciarse.
#[derive(Debug, Clone)]
pub struct VoiceLibrary {
    dir: PathBuf,
    selected: Arc<AtomicU32>,
    /// Cambia al descargar o quitar una voz: el motor vuelve a cargar el banco antes de la frase siguiente.
    generation: Arc<AtomicU64>,
}

impl VoiceLibrary {
    /// `dir` se crea al descargar la primera voz. `selected` es la voz de los ajustes.
    #[must_use]
    pub fn new(dir: PathBuf, selected: u32) -> Self {
        Self {
            dir,
            selected: Arc::new(AtomicU32::new(selected)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Cambia la voz con la que se lee a partir de la frase siguiente.
    pub fn select(&self, voice: u32) {
        self.selected.store(voice, Ordering::Relaxed);
    }

    /// La voz elegida; si es una descargable que no está en disco, la voz por defecto.
    #[must_use]
    pub fn selected(&self) -> u32 {
        self.usable(self.selected.load(Ordering::Relaxed))
    }

    pub(crate) fn usable(&self, voice: u32) -> u32 {
        if voice < BUILT_IN || pack_of(voice).is_some_and(|pack| self.path_of(pack).is_file()) {
            voice
        } else {
            TtsSupertonicSettings::DEFAULT_VOICE
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Las cincuenta voces, primero las del modelo.
    #[must_use]
    pub fn entries(&self) -> Vec<VoiceEntry> {
        let built_in = (0..BUILT_IN).map(|id| {
            let female = id < BUILT_IN / 2;
            VoiceEntry {
                id,
                name: format!("{}{}", if female { 'F' } else { 'M' }, id % 5 + 1),
                gender: gender(female),
                age: None,
                built_in: true,
                installed: true,
            }
        });
        let packs = PACKS.iter().map(|pack| VoiceEntry {
            id: BUILT_IN + pack.number,
            name: format!("P{:02}", pack.number),
            gender: gender(pack.female),
            age: Some(pack.age),
            built_in: false,
            installed: self.path_of(pack).is_file(),
        });
        built_in.chain(packs).collect()
    }

    /// Descarga la voz `voice`, comprueba su tamaño, su huella y su forma, y la deja en disco.
    pub async fn download(&self, voice: u32) -> Result<(), VoiceError> {
        let pack = pack_of(voice).ok_or(VoiceError::Unknown)?;
        let url = format!("{BASE_URL}/{REVISION}/new-voices/P{:02}.json", pack.number);
        let network = |error: reqwest::Error| VoiceError::Download(error.without_url().to_string());
        let client = reqwest::Client::builder()
            .timeout(DOWNLOAD_TIMEOUT)
            .build()
            .map_err(network)?;
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(network)?;
        // Se lee por partes para no aceptar más bytes que los del catálogo.
        let mut body = Vec::with_capacity(pack.size);
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if body.len() + chunk.len() > pack.size {
                return Err(VoiceError::Corrupt);
            }
            body.extend_from_slice(&chunk);
        }
        self.install(pack, &body)
    }

    fn install(&self, pack: &Pack, body: &[u8]) -> Result<(), VoiceError> {
        if body.len() != pack.size || hex(&Sha256::digest(body)) != pack.sha256 {
            return Err(VoiceError::Corrupt);
        }
        parse_style(body).ok_or(VoiceError::Corrupt)?;
        write_atomic(&self.dir, &self.path_of(pack), body)?;
        self.generation.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Borra una voz descargada. Quitar una que no está no es un error.
    pub fn remove(&self, voice: u32) -> Result<(), VoiceError> {
        let pack = pack_of(voice).ok_or(VoiceError::Unknown)?;
        match fs::remove_file(self.path_of(pack)) {
            Ok(()) => {
                self.generation.fetch_add(1, Ordering::Release);
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(VoiceError::Disk(error.to_string())),
        }
    }

    /// El `voice.bin` que debe cargar el motor: el del modelo si no hay voces descargadas, o el banco con ellas.
    /// Ante cualquier problema devuelve el del modelo y lo anota en el registro.
    pub(crate) fn voice_file(&self, model_file: &Path) -> PathBuf {
        match self.write_bank(model_file) {
            Ok(Some(bank)) => bank,
            Ok(None) => model_file.to_path_buf(),
            Err(error) => {
                log::warn!("tts: se usan solo las voces del modelo: {error}");
                model_file.to_path_buf()
            }
        }
    }

    fn write_bank(&self, model_file: &Path) -> Result<Option<PathBuf>, VoiceError> {
        let installed: Vec<(&Pack, Style)> = PACKS
            .iter()
            .filter_map(|pack| {
                let body = fs::read(self.path_of(pack)).ok()?;
                // Se vuelve a comprobar la huella: el archivo pudo cambiar desde que se descargó.
                (body.len() == pack.size && hex(&Sha256::digest(&body)) == pack.sha256)
                    .then(|| parse_style(&body))
                    .flatten()
                    .map(|style| (pack, style))
            })
            .collect();
        if installed.is_empty() {
            return Ok(None);
        }
        let model = fs::read(model_file).map_err(|error| VoiceError::Disk(error.to_string()))?;
        let bank = build_bank(&model, &installed).ok_or_else(|| {
            VoiceError::Disk("el voice.bin del modelo no tiene la forma esperada".into())
        })?;
        let path = self.dir.join("bank.bin");
        write_atomic(&self.dir, &path, &bank)?;
        Ok(Some(path))
    }

    fn path_of(&self, pack: &Pack) -> PathBuf {
        self.dir.join(format!("P{:02}.json", pack.number))
    }
}

/// Los dos tensores de una voz, ya aplanados.
struct Style {
    ttl: Vec<f32>,
    dp: Vec<f32>,
}

fn gender(female: bool) -> VoiceGender {
    if female {
        VoiceGender::Female
    } else {
        VoiceGender::Male
    }
}

fn pack_of(voice: u32) -> Option<&'static Pack> {
    let number = voice.checked_sub(BUILT_IN)?;
    PACKS.iter().find(|pack| pack.number == number)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_style(body: &[u8]) -> Option<Style> {
    let json: serde_json::Value = serde_json::from_slice(body).ok()?;
    let tensor = |name: &str, len: usize| {
        let mut values = Vec::with_capacity(len);
        flatten(json.get(name)?.get("data")?, &mut values)?;
        (values.len() == len).then_some(values)
    };
    Some(Style {
        ttl: tensor("style_ttl", TTL)?,
        dp: tensor("style_dp", DP)?,
    })
}

/// Aplana los arreglos anidados de números; `None` si hay otra cosa o un valor no finito.
fn flatten(value: &serde_json::Value, out: &mut Vec<f32>) -> Option<()> {
    if let Some(items) = value.as_array() {
        items.iter().try_for_each(|item| flatten(item, out))
    } else {
        #[allow(clippy::cast_possible_truncation)] // el modelo trabaja en f32
        let number = value.as_f64()? as f32;
        number.is_finite().then(|| out.push(number))
    }
}

/// Une las diez voces del `voice.bin` del modelo con las descargadas. `None` si el del modelo no tiene las dimensiones
/// esperadas.
fn build_bank(model: &[u8], installed: &[(&Pack, Style)]) -> Option<Vec<u8>> {
    let built_in = BUILT_IN as usize;
    if model.len() != HEADER + built_in * (TTL + DP) * 4 || model[..HEADER] != header(built_in)[..]
    {
        return None;
    }
    let (ttl, dp) = model[HEADER..].split_at(built_in * TTL * 4);
    let fallback = TtsSupertonicSettings::DEFAULT_VOICE as usize;
    let mut bank = header(BANK_VOICES);
    let mut push = |block: &[u8], size: usize, pick: fn(&Style) -> &[f32]| {
        bank.extend_from_slice(block);
        for slot in built_in..BANK_VOICES {
            let id = u32::try_from(slot).ok();
            match installed
                .iter()
                .find(|(pack, _)| id == Some(BUILT_IN + pack.number))
            {
                Some((_, style)) => bank.extend(pick(style).iter().flat_map(|v| v.to_le_bytes())),
                None => {
                    bank.extend_from_slice(&block[fallback * size * 4..(fallback + 1) * size * 4])
                }
            }
        }
    };
    push(ttl, TTL, |style| &style.ttl);
    push(dp, DP, |style| &style.dp);
    Some(bank)
}

fn header(voices: usize) -> Vec<u8> {
    let voices = i64::try_from(voices).unwrap_or_default();
    [voices, 50, 256, voices, 8, 16]
        .iter()
        .flat_map(|dim| dim.to_le_bytes())
        .collect()
}

/// Escribe a un archivo parcial y lo renombra: nadie ve un archivo a medias.
fn write_atomic(dir: &Path, path: &Path, body: &[u8]) -> Result<(), VoiceError> {
    let disk = |error: std::io::Error| VoiceError::Disk(error.to_string());
    fs::create_dir_all(dir).map_err(disk)?;
    let partial = path.with_extension("part");
    fs::write(&partial, body).map_err(disk)?;
    fs::rename(&partial, path).map_err(|error| {
        let _ = fs::remove_file(&partial);
        disk(error)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(name: &str) -> VoiceLibrary {
        let dir = std::env::temp_dir().join(format!("syon-voces-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        VoiceLibrary::new(dir, 5)
    }

    fn model_bank() -> Vec<u8> {
        let mut bank = header(10);
        for (size, base) in [(TTL, 0.0_f32), (DP, 100.0)] {
            for voice in 0..10_u8 {
                let value = (base + f32::from(voice)).to_le_bytes();
                bank.extend(std::iter::repeat_n(value, size).flatten());
            }
        }
        bank
    }

    #[test]
    fn el_catalogo_tiene_cincuenta_voces_con_numeros_distintos() {
        let entries = library("catalogo").entries();
        assert_eq!(entries.len(), BANK_VOICES);
        assert!(entries.iter().enumerate().all(|(i, e)| e.id as usize == i));
        assert_eq!(entries[5].name, "M1");
        assert_eq!(entries[10].name, "P00");
        assert_eq!(TtsSupertonicSettings::MAX_VOICE as usize, BANK_VOICES - 1);
        assert!(entries[..10].iter().all(|e| e.installed));
        assert!(entries[10..].iter().all(|e| !e.installed));
    }

    #[test]
    fn una_voz_sin_descargar_cae_en_la_voz_por_defecto() {
        let library = library("defecto");
        library.select(20);
        assert_eq!(library.selected(), 5);
        library.select(3);
        assert_eq!(library.selected(), 3);
    }

    #[test]
    fn el_banco_pone_cada_voz_en_su_numero_y_rellena_los_huecos() {
        let style = Style {
            ttl: vec![7.5; TTL],
            dp: vec![8.5; DP],
        };
        let bank = build_bank(&model_bank(), &[(&PACKS[2], style)]).unwrap();
        assert_eq!(bank.len(), HEADER + BANK_VOICES * (TTL + DP) * 4);
        assert_eq!(bank[..HEADER], header(BANK_VOICES)[..]);
        let value = |offset: usize| {
            let at = HEADER + offset * 4;
            f32::from_le_bytes(bank[at..at + 4].try_into().unwrap())
        };
        assert_eq!(value(12 * TTL), 7.5);
        assert_eq!(value(11 * TTL), 5.0, "hueco: voz por defecto");
        assert_eq!(value(BANK_VOICES * TTL + 12 * DP), 8.5);
        assert_eq!(value(BANK_VOICES * TTL + 49 * DP), 105.0);
    }

    #[test]
    fn un_voice_bin_con_otra_forma_no_se_mezcla() {
        let mut model = model_bank();
        model.pop();
        assert!(build_bank(&model, &[]).is_none());
    }

    #[test]
    fn lo_que_no_coincide_con_la_huella_no_se_instala() {
        let library = library("huella");
        let body = vec![b'{'; PACKS[0].size];
        assert_eq!(library.install(&PACKS[0], &body), Err(VoiceError::Corrupt));
        assert_eq!(library.generation(), 0);
        assert!(!library.dir.exists());
    }

    #[test]
    fn un_estilo_incompleto_no_se_acepta() {
        assert!(
            parse_style(br#"{"style_ttl":{"data":[[1.0]]},"style_dp":{"data":[1.0]}}"#).is_none()
        );
    }

    #[test]
    fn solo_las_descargables_se_quitan() {
        let library = library("quitar");
        assert_eq!(library.remove(3), Err(VoiceError::Unknown));
        assert_eq!(library.remove(12), Ok(()));
    }
}
