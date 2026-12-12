use std::{
    fs,
    path::{Path, PathBuf},
};
use syon_app::{OverlaySettings, Settings, SettingsError, SettingsStore, UiSettings};
use syon_domain::Platform;

use syon_storage_toml::TomlSettingsStore;

use crate::engine::Engine;

/// Ajustes con los que arranca SYON y, si hubo un problema al leerlos, cuál fue.
#[derive(Debug)]
pub(crate) struct LoadedSettings {
    pub(crate) settings: Settings,
    /// Problema de la lectura. Se atiende con [`recover`] cuando el registro ya está instalado:
    /// el nivel del registro sale de los ajustes, así que todavía no hay dónde avisar.
    pub(crate) problem: Option<SettingsError>,
    /// Secciones inválidas que se descartaron al leer (P18): usan sus valores por defecto y el
    /// resto de los ajustes sigue siendo válido. Se atienden con [`recover_sections`].
    pub(crate) warnings: Vec<String>,
}

/// Lee los ajustes sin tocar el disco ni fallar (ADR-0010). Si no se pueden leer, devuelve los
/// valores por defecto y el problema, para que lo atienda [`recover`] más tarde.
pub(crate) fn read_settings(store: &dyn SettingsStore) -> LoadedSettings {
    match store.load() {
        Ok(load) => LoadedSettings {
            settings: load.settings,
            problem: None,
            warnings: load.warnings,
        },
        Err(error) => LoadedSettings {
            settings: Settings::default(),
            problem: Some(error),
            warnings: Vec::new(),
        },
    }
}

/// Atiende el problema de una lectura que falló entera y devuelve el aviso para el registro
/// (ADR-0010):
///
/// - Si el contenido es inválido, el archivo se aparta como `<nombre>.invalid` (sustituyendo a un
///   apartado anterior). No se guarda nada: el siguiente `save` crea un archivo nuevo, y lo que
///   había escrito el usuario sigue en el apartado.
/// - Si no se puede acceder al archivo, no se toca nada.
///
/// Es lo único del arranque que cambia el disco por culpa de los ajustes, y por eso se llama solo
/// cuando el registro ya se instaló: un arranque que va a fallar no debe mover el archivo.
pub(crate) fn recover(error: &SettingsError, file: &Path) -> String {
    match error {
        SettingsError::Invalid { .. } => {
            let backup = backup_path(file);
            let outcome = match fs::rename(file, &backup) {
                Ok(()) => format!(
                    "se movió el archivo a {} y se usan los valores por defecto",
                    backup.display()
                ),
                Err(rename_error) => format!(
                    "no se pudo apartar el archivo ({rename_error}); se usan los valores por \
                     defecto y no se escribe nada"
                ),
            };
            format!("{error}; {outcome}")
        }
        SettingsError::Io { .. } => {
            format!("{error}; se usan los valores por defecto y no se escribe nada")
        }
    }
}

/// Atiende las secciones descartadas al leer y devuelve el aviso para el registro (P18).
///
/// El archivo se deja donde está, con el resto de los ajustes válidos, y se copia como
/// `<nombre>.invalid` (sustituyendo a una copia anterior) para que lo que escribió la persona en la
/// sección inválida no se pierda cuando un guardado posterior la reemplace por sus valores por
/// defecto. Si la copia falla, no se escribe nada más y se avisa. Se llama solo cuando el registro
/// ya se instaló, igual que [`recover`].
pub(crate) fn recover_sections(warnings: &[String], file: &Path) -> String {
    let backup = backup_path(file);
    let outcome = match fs::copy(file, &backup) {
        Ok(_) => format!("el archivo original quedó copiado en {}", backup.display()),
        Err(copy_error) => {
            format!("no se pudo copiar el archivo original ({copy_error}); no se escribe nada")
        }
    };
    format!(
        "{}; el resto de los ajustes se conserva y {outcome}",
        warnings.join("; ")
    )
}

/// `settings.toml` → `settings.toml.invalid`.
fn backup_path(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".invalid");
    file.with_file_name(name)
}

impl Engine {
    /// Guarda si `platform` se arranca con la aplicación (`enabled`) y, para Kick, el canal que escucha, y recarga los
    /// ajustes. `channel` solo se usa con Kick y se ignora si está en blanco; Twitch escucha el canal de la cuenta que
    /// inicia sesión. Mismas garantías que [`Engine::save_ui`]: parte del archivo en disco y no escribe nada si no se
    /// puede leer o tiene secciones inválidas.
    pub fn save_platform(
        &mut self,
        platform: Platform,
        enabled: bool,
        channel: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let store = TomlSettingsStore::new(self.paths().settings_file());
        let load = store.load().map_err(|error| error.to_string())?;
        if !load.warnings.is_empty() {
            return Err(format!(
                "no se guardó: corrige antes settings.toml ({})",
                load.warnings.join("; ")
            ));
        }
        let mut settings = load.settings;
        match platform {
            Platform::Kick => {
                settings.kick.enabled = enabled;
                let channel = channel.map(str::trim).filter(|channel| !channel.is_empty());
                if let Some(channel) = channel.filter(|channel| *channel != settings.kick.channel) {
                    // Otro canal: los ids que se resolvieron para el anterior ya no valen.
                    channel.clone_into(&mut settings.kick.channel);
                    settings.kick.channel_id = None;
                    settings.kick.chatroom_id = None;
                }
            }
            Platform::Twitch => settings.twitch.enabled = enabled,
        }
        TomlSettingsStore::check(&settings)?;
        store.save(&settings).map_err(|error| error.to_string())?;
        self.reload_settings()
    }

    /// Guarda las preferencias de la interfaz (`[ui]`: tema, idioma y segundo plano) y recarga los ajustes. Parte del
    /// archivo tal como está en disco y no escribe nada si no se puede leer, si tiene secciones inválidas (guardarlo las
    /// cambiaría por sus valores por defecto) o si el resultado no sería válido; devuelve los avisos de la recarga.
    pub fn save_ui(&mut self, ui: UiSettings) -> Result<Vec<String>, String> {
        self.save_edited(|settings| settings.ui = ui)
    }

    /// Guarda la voz elegida (`[tts.supertonic] voice`) con las mismas garantías que [`Self::save_ui`]. Se aplica a
    /// la frase siguiente, sin reiniciar.
    pub fn save_voice(&mut self, voice: u32) -> Result<Vec<String>, String> {
        self.save_edited(|settings| settings.tts.supertonic.voice = voice)
    }

    /// Guarda la sección `[overlay]` (servidor, apariencia y widgets) con las mismas garantías que [`Self::save_ui`].
    /// El servidor y los widgets leen sus ajustes al arrancar: lo guardado se aplica al reiniciar SYON.
    pub fn save_overlay(&mut self, overlay: OverlaySettings) -> Result<Vec<String>, String> {
        self.save_edited(|settings| settings.overlay = overlay)
    }

    /// Parte del archivo tal como está en disco, le aplica `edit`, lo valida, lo escribe y recarga. No escribe nada si
    /// el archivo no se puede leer, si tiene secciones inválidas o si el resultado no sería válido.
    fn save_edited(&mut self, edit: impl FnOnce(&mut Settings)) -> Result<Vec<String>, String> {
        let store = TomlSettingsStore::new(self.paths().settings_file());
        let load = store.load().map_err(|error| error.to_string())?;
        if !load.warnings.is_empty() {
            return Err(format!(
                "no se guardó: corrige antes settings.toml ({})",
                load.warnings.join("; ")
            ));
        }
        let mut settings = load.settings;
        edit(&mut settings);
        TomlSettingsStore::check(&settings)?;
        store.save(&settings).map_err(|error| error.to_string())?;
        self.reload_settings()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use syon_app::LogLevel;
    use syon_storage_toml::TomlSettingsStore;

    /// Carpeta temporal única que se borra al soltarla.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("syon-settings-{}-{n}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("settings.toml")
        }

        fn entries(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Resultado de leer y, si hubo un problema, atenderlo: lo que hace `Engine::start`.
    struct Outcome {
        settings: Settings,
        warning: Option<String>,
    }

    fn load(dir: &TempDir) -> Outcome {
        load_with(&TomlSettingsStore::new(dir.file()), &dir.file())
    }

    fn load_with(store: &TomlSettingsStore, file: &Path) -> Outcome {
        let loaded = read_settings(store);
        let warning = match &loaded.problem {
            Some(error) => Some(recover(error, file)),
            None if !loaded.warnings.is_empty() => Some(recover_sections(&loaded.warnings, file)),
            None => None,
        };
        Outcome {
            settings: loaded.settings,
            warning,
        }
    }

    #[test]
    fn sin_archivo_usa_los_valores_por_defecto_sin_aviso_ni_escribir() {
        let dir = TempDir::new();
        let loaded = load(&dir);
        assert_eq!(loaded.settings, Settings::default());
        assert!(loaded.warning.is_none());
        assert_eq!(dir.entries(), 0);
    }

    #[test]
    fn un_archivo_valido_se_carga_sin_aviso() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[logging]\nlevel = \"debug\"\n").unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded.settings.logging.level, LogLevel::Debug);
        assert!(loaded.warning.is_none());
        assert!(dir.file().is_file());
    }

    #[test]
    fn un_archivo_invalido_se_aparta_y_se_usan_los_valores_por_defecto() {
        let dir = TempDir::new();
        let broken = "schema_version = \"uno\"\n";
        fs::write(dir.file(), broken).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded.settings, Settings::default());
        let warning = loaded.warning.expect("debe avisar");
        assert!(warning.contains("schema_version"), "{warning}");
        assert!(warning.contains("settings.toml.invalid"), "{warning}");
        assert!(
            !dir.file().exists(),
            "no se guardan valores por defecto encima"
        );
        assert_eq!(
            fs::read_to_string(backup_path(&dir.file())).unwrap(),
            broken
        );
        assert_eq!(dir.entries(), 1);
    }

    #[test]
    fn leer_no_toca_el_disco_aunque_el_archivo_sea_invalido() {
        let dir = TempDir::new();
        let broken = "schema_version = \"uno\"\n";
        fs::write(dir.file(), broken).unwrap();
        let loaded = read_settings(&TomlSettingsStore::new(dir.file()));
        assert_eq!(loaded.settings, Settings::default());
        assert!(matches!(
            loaded.problem,
            Some(SettingsError::Invalid { .. })
        ));
        assert_eq!(fs::read_to_string(dir.file()).unwrap(), broken);
        assert_eq!(dir.entries(), 1);
    }

    #[test]
    fn un_segundo_archivo_invalido_sustituye_al_apartado_anterior() {
        let dir = TempDir::new();
        fs::write(dir.file(), "primero = [").unwrap();
        load(&dir);
        fs::write(dir.file(), "segundo = [").unwrap();
        let loaded = load(&dir);
        assert!(loaded.warning.is_some());
        assert_eq!(
            fs::read_to_string(backup_path(&dir.file())).unwrap(),
            "segundo = ["
        );
        assert_eq!(dir.entries(), 1);
    }

    #[test]
    fn despues_de_apartarlo_un_guardado_crea_un_archivo_nuevo_y_conserva_el_apartado() {
        let dir = TempDir::new();
        fs::write(dir.file(), "roto = [").unwrap();
        let store = TomlSettingsStore::new(dir.file());
        let loaded = load_with(&store, &dir.file());
        let mut settings = loaded.settings;
        settings.logging.level = LogLevel::Warn;
        syon_app::SettingsStore::save(&store, &settings).unwrap();
        assert_eq!(store.load().unwrap().settings, settings);
        assert_eq!(
            fs::read_to_string(backup_path(&dir.file())).unwrap(),
            "roto = ["
        );
    }

    #[test]
    fn si_no_se_puede_apartar_el_archivo_queda_intacto_y_se_avisa() {
        let dir = TempDir::new();
        fs::write(dir.file(), "roto = [").unwrap();
        // Una carpeta no vacía con el nombre del apartado hace fallar el renombrado.
        fs::create_dir_all(backup_path(&dir.file()).join("dentro")).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded.settings, Settings::default());
        let warning = loaded.warning.expect("debe avisar");
        assert!(
            warning.contains("no se pudo apartar el archivo"),
            "{warning}"
        );
        assert_eq!(fs::read_to_string(dir.file()).unwrap(), "roto = [");
    }

    #[test]
    fn un_error_en_tts_descarta_solo_esa_seccion_y_conserva_el_resto() {
        let dir = TempDir::new();
        let original = "[logging]\nlevel = \"debug\"\n\n[kick]\nchannel = \"ana\"\n\n[tts]\nqueue_size = 500\n";
        fs::write(dir.file(), original).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded.settings.logging.level, LogLevel::Debug);
        assert_eq!(loaded.settings.kick.channel, "ana");
        assert_eq!(loaded.settings.tts, Settings::default().tts);
        let warning = loaded.warning.expect("debe avisar");
        assert!(warning.contains("[tts]"), "{warning}");
        assert!(warning.contains("tts.queue_size"), "{warning}");
        assert!(warning.contains("settings.toml.invalid"), "{warning}");
        // El archivo sigue en su sitio con su contenido y hay una copia idéntica.
        assert_eq!(fs::read_to_string(dir.file()).unwrap(), original);
        assert_eq!(
            fs::read_to_string(backup_path(&dir.file())).unwrap(),
            original
        );
        assert_eq!(dir.entries(), 2);
    }

    #[test]
    fn leer_no_toca_el_disco_aunque_una_seccion_sea_invalida() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[tts]\nqueue_size = 500\n").unwrap();
        let loaded = read_settings(&TomlSettingsStore::new(dir.file()));
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.warnings.len(), 1);
        assert_eq!(dir.entries(), 1);
    }

    #[test]
    fn si_no_se_puede_copiar_el_archivo_con_una_seccion_invalida_queda_intacto_y_se_avisa() {
        let dir = TempDir::new();
        let original = "[kick]\nchannel = \"ana\"\n\n[tts]\nqueue_size = 500\n";
        fs::write(dir.file(), original).unwrap();
        // Una carpeta con el nombre de la copia hace fallar el copiado.
        fs::create_dir_all(backup_path(&dir.file()).join("dentro")).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded.settings.kick.channel, "ana");
        let warning = loaded.warning.expect("debe avisar");
        assert!(
            warning.contains("no se pudo copiar el archivo"),
            "{warning}"
        );
        assert_eq!(fs::read_to_string(dir.file()).unwrap(), original);
    }

    #[test]
    fn un_error_de_acceso_usa_los_valores_por_defecto_y_no_toca_nada() {
        let dir = TempDir::new();
        // Una carpeta con el nombre del archivo: leerla es un error de E/S, no un contenido inválido.
        fs::create_dir(dir.file()).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded.settings, Settings::default());
        let warning = loaded.warning.expect("debe avisar");
        assert!(warning.contains("no se pudo acceder"), "{warning}");
        assert!(dir.file().is_dir());
        assert_eq!(dir.entries(), 1);
    }
}
