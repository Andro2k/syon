use crate::format;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};
use syon_app::{SCHEMA_VERSION, Settings, SettingsError, SettingsLoad, SettingsStore};

/// Serializa los guardados de todo el proceso. Dos `save` a la vez usarían el mismo temporal
/// (`settings.toml.<pid>.tmp`) y uno encontraría que el otro ya lo renombró. Además, dos
/// `rename` simultáneos sobre el mismo destino pueden fallar según la plataforma (no se ha
/// verificado en Windows). Guardar es raro y el archivo es pequeño, así que un cierre único
/// es más simple que un temporal distinto por llamada.
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Guarda los ajustes en un archivo TOML cuya ruta recibe por constructor: este tipo no
/// consulta el sistema operativo para ubicarla (diseño 001, sección 7).
#[derive(Debug, Clone)]
pub struct TomlSettingsStore {
    path: PathBuf,
}

impl TomlSettingsStore {
    /// Crea el adaptador para el archivo `path`. No toca el disco hasta `load` o `save`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Ruta del archivo de ajustes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Archivo temporal de `save`: misma carpeta que el destino para que el `rename` no
    /// cruce de sistema de archivos; lleva el pid para no chocar con otro proceso.
    fn temp_path(&self) -> PathBuf {
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}.tmp", std::process::id()));
        self.path.with_file_name(name)
    }

    fn io_error(&self, source: io::Error) -> SettingsError {
        SettingsError::Io {
            path: self.path.clone(),
            source,
        }
    }

    fn invalid(&self, detail: impl ToString) -> SettingsError {
        SettingsError::Invalid {
            path: self.path.clone(),
            detail: detail.to_string(),
        }
    }

    /// Comprueba que `settings` se podría volver a leer sin descartar ninguna sección, sin tocar el disco. Quien
    /// guarda cambios del usuario lo llama antes para no escribir valores que la lectura rechazaría.
    pub fn check(settings: &Settings) -> Result<(), String> {
        let content = format::render(settings).map_err(|error| error.to_string())?;
        let warnings = format::parse(&content)?.warnings;
        if warnings.is_empty() {
            Ok(())
        } else {
            Err(warnings.join("; "))
        }
    }

    /// Rechaza el guardado si el archivo en disco, o los ajustes recibidos, son de un esquema más
    /// nuevo que `SCHEMA_VERSION` (ADR-0019). Reescribirlo borraría las claves que esta versión no
    /// conoce. Un archivo ausente o ilegible no bloquea: `load` ya lo trata aparte.
    fn refuse_newer_schema(&self, settings: &Settings) -> Result<(), SettingsError> {
        let on_disk = fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| format::schema_version(&text));
        let found = on_disk.unwrap_or(0).max(settings.schema_version);
        if found > SCHEMA_VERSION {
            return Err(self.invalid(format!(
                "schema_version {found} es más nuevo que el {SCHEMA_VERSION} que conoce esta \
                 versión de SYON; no se guarda para no perder las claves que no conoce"
            )));
        }
        Ok(())
    }

    /// Escribe `content` en el temporal y lo sincroniza a disco antes del `rename`.
    fn write_temp(temp: &Path, content: &str) -> io::Result<()> {
        let mut file = File::create(temp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()
    }
}

impl SettingsStore for TomlSettingsStore {
    fn load(&self) -> Result<SettingsLoad, SettingsError> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(SettingsLoad::default());
            }
            Err(error) => return Err(self.io_error(error)),
        };
        let text = String::from_utf8(bytes)
            .map_err(|_| self.invalid("el archivo no es texto UTF-8 válido"))?;
        format::parse(&text).map_err(|detail| self.invalid(detail))
    }

    fn save(&self, settings: &Settings) -> Result<(), SettingsError> {
        let content = format::render(settings).map_err(|error| self.invalid(error))?;
        let _guard = SAVE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        self.refuse_newer_schema(settings)?;
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|error| self.io_error(error))?;
        }
        let temp = self.temp_path();
        let result = Self::write_temp(&temp, &content).and_then(|()| fs::rename(&temp, &self.path));
        if let Err(error) = result {
            // Mejor esfuerzo: el temporal no debe quedar huérfano; el original sigue intacto.
            let _ = fs::remove_file(&temp);
            return Err(self.io_error(error));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use syon_app::{
        ChatCommand, ChatUserFilter, KickSettings, LogLevel, MinimumChatRole, TwitchSettings,
    };
    use syon_domain::Platform;

    /// Carpeta temporal única que se borra al soltarla (sin dependencias de prueba).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("syon-toml-{}-{n}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("settings.toml")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn debug_settings() -> Settings {
        let mut settings = Settings::default();
        settings.logging.level = LogLevel::Debug;
        settings
    }

    #[test]
    fn sin_archivo_se_cargan_los_valores_por_defecto_y_no_se_escribe_nada() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        assert_eq!(store.load().unwrap().settings, Settings::default());
        assert!(!dir.file().exists());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn guardar_y_cargar_devuelve_lo_mismo_para_cada_nivel() {
        let levels = [
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ];
        for level in levels {
            let dir = TempDir::new();
            let store = TomlSettingsStore::new(dir.file());
            let mut settings = Settings::default();
            settings.logging.level = level;
            store.save(&settings).unwrap();
            assert_eq!(store.load().unwrap().settings, settings);
        }
    }

    #[test]
    fn el_archivo_guardado_lleva_schema_version_y_la_seccion_logging() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        store.save(&debug_settings()).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains(&format!("schema_version = {SCHEMA_VERSION}")));
        assert!(text.contains("[logging]"));
        assert!(text.contains("level = \"debug\""));
    }

    #[test]
    fn check_rechaza_lo_que_la_lectura_descartaria() {
        let mut settings = Settings::default();
        assert!(TomlSettingsStore::check(&settings).is_ok());
        settings.chat.command_cooldown_seconds = 0;
        assert!(TomlSettingsStore::check(&settings).is_err());
    }

    #[test]
    fn save_crea_la_carpeta_si_no_existe_y_no_deja_temporales() {
        let dir = TempDir::new();
        let path = dir.0.join("config").join("syon").join("settings.toml");
        let store = TomlSettingsStore::new(&path);
        store.save(&Settings::default()).unwrap();
        assert!(path.is_file());
        let names: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn las_claves_desconocidas_se_ignoran() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "schema_version = 1\nfutura = true\n[logging]\nlevel = \"warn\"\ncolor = 3\n[otra]\nx = 1\n",
        )
        .unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert_eq!(loaded.logging.level, LogLevel::Warn);
        assert_eq!(loaded.schema_version, 1);
    }

    fn kick_settings() -> Settings {
        let mut settings = Settings::default();
        settings.kick.enabled = true;
        settings.kick.channel = "mi_canal".to_string();
        settings.kick.channel_id = Some(123);
        settings.kick.chatroom_id = Some(456);
        settings
    }

    #[test]
    fn guardar_y_cargar_devuelve_la_seccion_kick_completa() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        store.save(&kick_settings()).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("[kick]"));
        assert!(text.contains("channel = \"mi_canal\""));
        assert_eq!(store.load().unwrap().settings, kick_settings());
    }

    #[test]
    fn guardar_y_cargar_devuelve_la_seccion_twitch() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let mut settings = Settings::default();
        settings.twitch.enabled = true;
        store.save(&settings).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("[twitch]"), "{text}");
        assert_eq!(store.load().unwrap().settings, settings);
    }

    #[test]
    fn un_archivo_sin_twitch_o_con_claves_desconocidas_sigue_cargando() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[kick]\nenabled = true\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert!(!loaded.twitch.enabled);
        fs::write(dir.file(), "[twitch]\nenabled = true\ncanal = \"x\"\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert!(loaded.twitch.enabled);
    }

    #[test]
    fn un_tipo_incorrecto_en_twitch_nombra_la_clave() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[twitch]\nenabled = 3\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert_eq!(loaded.settings.twitch, TwitchSettings::default());
        assert!(
            loaded.warnings[0].contains("twitch.enabled"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn los_ids_de_kick_sin_definir_no_se_escriben() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let mut settings = kick_settings();
        settings.kick.channel_id = None;
        settings.kick.chatroom_id = None;
        store.save(&settings).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(!text.contains("channel_id"));
        assert!(!text.contains("chatroom_id"));
        assert_eq!(store.load().unwrap().settings, settings);
    }

    #[test]
    fn un_archivo_de_f1_sin_la_seccion_kick_sigue_cargando() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "schema_version = 1\n[logging]\nlevel = \"warn\"\n",
        )
        .unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert_eq!(loaded.logging.level, LogLevel::Warn);
        assert_eq!(loaded.kick, Default::default());
    }

    #[test]
    fn kick_ignora_claves_desconocidas_y_lee_las_conocidas() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "[kick]\nenabled = true\nchannel = \"x\"\nchatroom_id = 7\nfutura = 1\n",
        )
        .unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert!(loaded.kick.enabled);
        assert_eq!(loaded.kick.channel, "x");
        assert_eq!(loaded.kick.channel_id, None);
        assert_eq!(loaded.kick.chatroom_id, Some(7));
    }

    #[test]
    fn un_tipo_incorrecto_en_kick_nombra_la_clave() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[kick]\nenabled = \"si\"\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert_eq!(loaded.settings.kick, KickSettings::default());
        assert!(
            loaded.warnings[0].contains("kick.enabled"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn las_claves_ausentes_toman_su_valor_por_defecto() {
        let dir = TempDir::new();
        fs::write(dir.file(), "").unwrap();
        let store = TomlSettingsStore::new(dir.file());
        assert_eq!(store.load().unwrap().settings, Settings::default());
    }

    /// Una sección inválida no impide cargar: se descarta con un aviso que nombra la sección y la
    /// clave, esa sección queda con sus valores por defecto y el archivo no se toca (P18).
    fn assert_section_discarded(content: &str, section: &str, expected: &str) -> Settings {
        let dir = TempDir::new();
        fs::write(dir.file(), content).unwrap();
        let load = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert_eq!(load.warnings.len(), 1, "{:?}", load.warnings);
        let warning = &load.warnings[0];
        assert!(warning.contains(&format!("[{section}]")), "{warning}");
        assert!(
            warning.contains(expected),
            "falta {expected:?} en: {warning}"
        );
        assert_eq!(
            fs::read_to_string(dir.file()).unwrap(),
            content,
            "el archivo no debe tocarse"
        );
        load.settings
    }

    fn assert_invalid_and_untouched(content: &[u8], expected_in_detail: &[&str]) {
        let dir = TempDir::new();
        fs::write(dir.file(), content).unwrap();
        let store = TomlSettingsStore::new(dir.file());
        let error = store.load().unwrap_err();
        match &error {
            SettingsError::Invalid { path, detail } => {
                assert_eq!(path, &dir.file());
                for part in expected_in_detail {
                    assert!(detail.contains(part), "falta {part:?} en: {detail}");
                }
            }
            other => panic!("se esperaba Invalid y llegó {other:?}"),
        }
        assert!(error.to_string().contains("settings.toml"));
        assert_eq!(
            fs::read(dir.file()).unwrap(),
            content,
            "el archivo no debe tocarse"
        );
    }

    #[test]
    fn un_tipo_incorrecto_descarta_su_seccion_y_un_schema_version_ilegible_invalida_el_archivo() {
        assert_section_discarded("[logging]\nlevel = 5\n", "logging", "logging.level");
        assert_invalid_and_untouched(b"schema_version = \"uno\"\n", &["schema_version:"]);
    }

    #[test]
    fn un_nivel_desconocido_descarta_la_seccion_y_no_toca_el_archivo() {
        assert_section_discarded("[logging]\nlevel = \"ruidoso\"\n", "logging", "ruidoso");
    }

    #[test]
    fn la_seccion_ui_se_guarda_y_se_lee_igual() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let mut settings = Settings::default();
        settings.ui.theme = "Catppuccin Mocha".to_owned();
        settings.ui.language = "es".to_owned();
        settings.ui.keep_in_background = true;
        store.save(&settings).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("[ui]"), "{text}");
        let load = store.load().unwrap();
        assert!(load.warnings.is_empty(), "{:?}", load.warnings);
        assert_eq!(load.settings.ui, settings.ui);
    }

    #[test]
    fn sin_la_seccion_ui_se_usan_los_valores_por_defecto() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[logging]\nlevel = \"warn\"\n").unwrap();
        let load = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert!(load.warnings.is_empty(), "{:?}", load.warnings);
        assert_eq!(load.settings.ui, Settings::default().ui);
    }

    #[test]
    fn un_tema_desconocido_no_descarta_la_seccion_ui() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "[ui]\ntheme = \"Ya no existe\"\nkeep_in_background = true\n",
        )
        .unwrap();
        let load = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert!(load.warnings.is_empty(), "{:?}", load.warnings);
        assert_eq!(load.settings.ui.theme, "Ya no existe");
        assert!(load.settings.ui.keep_in_background);
    }

    #[test]
    fn un_valor_invalido_descarta_solo_la_seccion_ui() {
        assert_section_discarded("[ui]\ntheme = 5\n", "ui", "ui.theme");
        assert_section_discarded(
            "[ui]\nkeep_in_background = \"si\"\n",
            "ui",
            "keep_in_background",
        );
        let settings = assert_section_discarded("[ui]\nlanguage = \"  \"\n", "ui", "ui.language");
        assert_eq!(settings.ui, Settings::default().ui);
    }

    #[test]
    fn una_seccion_con_otro_tipo_se_descarta_y_nombra_la_clave_de_la_seccion() {
        assert_section_discarded("logging = 3\n", "logging", "logging:");
    }

    #[test]
    fn un_toml_roto_es_invalid_y_no_se_sobrescribe() {
        assert_invalid_and_untouched(b"[logging\nlevel = ", &[]);
    }

    #[test]
    fn un_archivo_que_no_es_utf8_es_invalid_y_no_se_sobrescribe() {
        assert_invalid_and_untouched(&[0xff, 0xfe, 0x00, 0x41], &["UTF-8 válido"]);
    }

    #[test]
    fn si_la_ruta_es_una_carpeta_load_devuelve_io() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(&dir.0);
        assert!(matches!(store.load(), Err(SettingsError::Io { .. })));
    }

    #[test]
    fn si_el_guardado_falla_el_archivo_anterior_queda_intacto() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        store.save(&Settings::default()).unwrap();
        let before = fs::read(dir.file()).unwrap();
        // Una carpeta con el nombre del temporal impide crearlo y hace fallar el guardado.
        fs::create_dir(store.temp_path()).unwrap();
        let error = store.save(&debug_settings()).unwrap_err();
        assert!(matches!(error, SettingsError::Io { .. }));
        assert_eq!(fs::read(dir.file()).unwrap(), before);
        assert_eq!(store.load().unwrap().settings, Settings::default());
    }

    #[test]
    fn si_el_rename_falla_no_queda_el_temporal() {
        let dir = TempDir::new();
        // El destino es una carpeta no vacía: el rename del temporal sobre ella falla.
        fs::create_dir_all(dir.file().join("dentro")).unwrap();
        let store = TomlSettingsStore::new(dir.file());
        let error = store.save(&Settings::default()).unwrap_err();
        assert!(matches!(error, SettingsError::Io { .. }));
        assert!(!store.temp_path().exists());
        assert!(dir.file().join("dentro").is_dir());
    }

    #[test]
    fn un_segundo_guardado_reemplaza_el_contenido() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        store.save(&Settings::default()).unwrap();
        store.save(&debug_settings()).unwrap();
        assert_eq!(store.load().unwrap().settings, debug_settings());
    }

    #[test]
    fn varios_guardados_a_la_vez_no_fallan_ni_dejan_temporales() {
        let dir = TempDir::new();
        // Dos instancias sobre el mismo archivo, como harían dos partes de la aplicación.
        let stores = [
            TomlSettingsStore::new(dir.file()),
            TomlSettingsStore::new(dir.file()),
        ];
        for _ in 0..25 {
            let results: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..8)
                    .map(|n| {
                        let store = &stores[n % 2];
                        scope.spawn(move || {
                            let mut settings = Settings::default();
                            settings.logging.level = [LogLevel::Warn, LogLevel::Debug][n % 2];
                            store.save(&settings)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            assert!(results.iter().all(Result::is_ok), "{results:?}");
        }
        let level = stores[0].load().unwrap().settings.logging.level;
        assert!(matches!(level, LogLevel::Warn | LogLevel::Debug));
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn el_adaptador_se_usa_como_trait_object() {
        let dir = TempDir::new();
        let store: Box<dyn SettingsStore> = Box::new(TomlSettingsStore::new(dir.file()));
        store.save(&debug_settings()).unwrap();
        assert_eq!(store.load().unwrap().settings, debug_settings());
    }

    #[test]
    fn no_guarda_si_el_archivo_es_de_un_esquema_mas_nuevo() {
        let dir = TempDir::new();
        let original = format!(
            "schema_version = {}\nfutura = true\n[logging]\nlevel = \"warn\"\n",
            SCHEMA_VERSION + 1
        );
        fs::write(dir.file(), &original).unwrap();
        let store = TomlSettingsStore::new(dir.file());
        let error = store.save(&Settings::default()).unwrap_err();
        assert!(matches!(error, SettingsError::Invalid { .. }), "{error}");
        // Con tildes bien escritas: una vez salió con la doble codificación rota.
        assert!(error.to_string().contains("más nuevo"), "{error}");
        assert!(error.to_string().contains("versión"), "{error}");
        assert_eq!(fs::read_to_string(dir.file()).unwrap(), original);
    }

    #[test]
    fn no_guarda_unos_ajustes_de_un_esquema_mas_nuevo_ni_crea_el_archivo() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let settings = Settings {
            schema_version: SCHEMA_VERSION + 1,
            ..Settings::default()
        };
        assert!(matches!(
            store.save(&settings),
            Err(SettingsError::Invalid { .. })
        ));
        assert!(!dir.file().exists());
    }

    #[test]
    fn un_archivo_del_esquema_actual_o_anterior_si_se_guarda() {
        let dir = TempDir::new();
        fs::write(dir.file(), format!("schema_version = {SCHEMA_VERSION}\n")).unwrap();
        let store = TomlSettingsStore::new(dir.file());
        store.save(&debug_settings()).unwrap();
        assert_eq!(store.load().unwrap().settings, debug_settings());
        fs::write(dir.file(), "schema_version = 0\n").unwrap();
        store.save(&debug_settings()).unwrap();
    }

    #[test]
    fn chat_round_trip_conserva_comandos_filtros_y_limites() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let mut settings = Settings::default();
        settings.chat.prefix = "?".into();
        settings.chat.commands.push(ChatCommand {
            name: "hola".into(),
            aliases: vec!["hi".into()],
            response: "Hola {user}: {args}".into(),
            enabled: true,
            platforms: vec![Platform::Kick, Platform::Twitch],
            allowed_roles: vec![MinimumChatRole::Vip, MinimumChatRole::Moderator],
            pattern: Some(r"(?i)\bhola\b".to_owned()),
            cooldown_seconds: 30,
        });
        settings.chat.ignored_users.push(ChatUserFilter {
            author_id: Some("17".into()),
            name: Some("robot".into()),
        });
        settings.chat.required_phrases.push("required".into());
        settings.chat.blocked_phrases.push("spam".into());
        settings.chat.command_cooldown_seconds = 7;
        settings.chat.response_cooldown_seconds = 6;
        settings.chat.platform_interval_seconds = 2;
        settings.chat.duplicate_window_seconds = 12;
        store.save(&settings).unwrap();
        assert_eq!(store.load().unwrap().settings, settings);
    }

    #[test]
    fn seccion_chat_ausente_conserva_compatibilidad_y_usa_defaults() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[logging]\nlevel = \"warn\"\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert_eq!(loaded.chat, Default::default());
        assert_eq!(loaded.logging.level, LogLevel::Warn);
    }

    #[test]
    fn guardar_y_cargar_conserva_la_voz() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let mut settings = Settings::default();
        settings.tts.enabled = true;
        settings.tts.read_chat = true;
        settings.tts.read_author = true;
        settings.tts.read_own_messages = true;
        settings.tts.platforms = vec![Platform::Twitch];
        settings.tts.min_role = MinimumChatRole::Subscriber;
        settings.tts.ignored_users.push(ChatUserFilter {
            author_id: Some("17".into()),
            name: None,
        });
        settings.tts.max_chars = 120;
        settings.tts.queue_size = 4;
        settings.tts.timeout_seconds = 30;
        settings.tts.supertonic.voice = 7;
        settings.tts.supertonic.speed = 1.25;
        settings.tts.supertonic.steps = 12;
        settings.tts.audio.volume = 0.7;
        store.save(&settings).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("speed = 1.25\n"), "{text}");
        assert!(text.contains("volume = 0.7\n"), "{text}");
        assert_eq!(store.load().unwrap().settings, settings);
    }

    #[test]
    fn seccion_tts_ausente_deja_la_voz_apagada() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[logging]\nlevel = \"warn\"\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert_eq!(loaded.tts, Default::default());
        assert!(!loaded.tts.enabled && !loaded.tts.read_chat);
    }

    #[test]
    fn tts_acepta_enteros_donde_se_espera_un_decimal_y_conserva_claves_ausentes() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "[tts]\nenabled = true\n[tts.supertonic]\nspeed = 2\n[tts.audio]\nvolume = 0\n",
        )
        .unwrap();
        let tts = TomlSettingsStore::new(dir.file())
            .load()
            .unwrap()
            .settings
            .tts;
        assert!(tts.enabled);
        assert_eq!(tts.supertonic.speed, 2.0);
        assert_eq!(tts.audio.volume, 0.0);
        assert_eq!(tts.max_chars, 200);
        assert_eq!(tts.queue_size, 8);
    }

    #[test]
    fn una_seccion_tts_kokoro_antigua_se_ignora_sin_error_y_no_se_migra() {
        let dir = TempDir::new();
        // Incluye valores que `[tts.kokoro]` ya no valida, y claves de programas externos que
        // tampoco existen ya: nada de eso debe descartar la sección `[tts]`.
        fs::write(
            dir.file(),
            "[tts]\nenabled = true\n[tts.kokoro]\nvoice = 53\nspeed = 0.1\nexecutable = \"x\"\n",
        )
        .unwrap();
        let store = TomlSettingsStore::new(dir.file());
        let loaded = store.load().unwrap();
        assert!(loaded.settings.tts.enabled);
        // La voz de Kokoro no se traslada a la de Supertonic.
        assert_eq!(loaded.settings.tts.supertonic, Default::default());
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);

        // Al guardar, la sección antigua desaparece del archivo.
        store.save(&loaded.settings).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(!text.contains("kokoro"), "{text}");
        assert!(text.contains("[tts.supertonic]"), "{text}");
    }

    #[test]
    fn tts_supertonic_conserva_claves_ausentes_y_acepta_los_extremos() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "[tts.supertonic]\nvoice = 9\nsteps = 16\nspeed = 2\n",
        )
        .unwrap();
        let tts = TomlSettingsStore::new(dir.file())
            .load()
            .unwrap()
            .settings
            .tts;
        assert_eq!((tts.supertonic.voice, tts.supertonic.steps), (9, 16));
        assert_eq!(tts.supertonic.speed, 2.0);

        fs::write(dir.file(), "[tts.supertonic]\nvoice = 3\n").unwrap();
        let tts = TomlSettingsStore::new(dir.file())
            .load()
            .unwrap()
            .settings
            .tts;
        assert_eq!(tts.supertonic.voice, 3);
        assert_eq!(tts.supertonic.speed, 1.0);
        assert_eq!(tts.supertonic.steps, 8);
    }

    #[test]
    fn valida_tts_y_no_modifica_el_archivo_invalido() {
        for (content, expected) in [
            ("[tts]\nmax_chars = 0\n", "tts.max_chars"),
            ("[tts]\nmax_chars = 2001\n", "tts.max_chars"),
            ("[tts]\nqueue_size = 0\n", "tts.queue_size"),
            ("[tts]\nqueue_size = 101\n", "tts.queue_size"),
            ("[tts]\ntimeout_seconds = 0\n", "tts.timeout_seconds"),
            ("[tts]\ntimeout_seconds = 301\n", "tts.timeout_seconds"),
            ("[tts.supertonic]\nvoice = 50\n", "tts.supertonic.voice"),
            ("[tts.supertonic]\nspeed = 0.4\n", "tts.supertonic.speed"),
            ("[tts.supertonic]\nspeed = nan\n", "tts.supertonic.speed"),
            ("[tts.supertonic]\nsteps = 3\n", "tts.supertonic.steps"),
            ("[tts.supertonic]\nsteps = 17\n", "tts.supertonic.steps"),
            ("[tts.audio]\nvolume = 1.5\n", "tts.audio.volume"),
            ("[tts.audio]\nvolume = -0.1\n", "tts.audio.volume"),
            ("[tts]\nmin_role = \"owner\"\n", "tts.min_role"),
            ("[tts]\nplatforms = [\"youtube\"]\n", "tts.platforms"),
            ("[[tts.ignored_users]]\n", "tts.ignored_users"),
            ("[tts]\nmax_chars = \"mucho\"\n", "tts"),
        ] {
            let settings = assert_section_discarded(content, "tts", expected);
            assert_eq!(settings.tts, Default::default(), "{content}");
        }
    }

    #[test]
    fn valida_chat_y_no_modifica_el_archivo_invalido() {
        for (content, expected) in [
            ("[chat]\nprefix = \"\"\n", "chat.prefix"),
            (
                "[[chat.commands]]\nname = \"x\"\nresponse = \"r\"\nminimum_role = \"owner\"\n",
                "chat.commands",
            ),
            (
                "[[chat.commands]]\nname = \"x\"\nresponse = \"r\"\nplatforms = [\"youtube\"]\n",
                "platforms",
            ),
            (
                "[chat]\ncommand_cooldown_seconds = 0\n",
                "command_cooldown_seconds",
            ),
            (
                "[chat]\nresponse_cooldown_seconds = 0\n",
                "response_cooldown_seconds",
            ),
            ("[chat]\nblocked_phrases = [\"\"]\n", "chat.blocked_phrases"),
            (
                "[[chat.commands]]\nname = \"x\"\nresponse = \"r\"\n[[chat.commands]]\nname = \"X\"\nresponse = \"r\"\n",
                "duplicado",
            ),
            (
                "[[chat.commands]]\nname = \"hola mundo\"\nresponse = \"r\"\n",
                "espacios",
            ),
            (
                "[[chat.commands]]\nname = \"!hola\"\nresponse = \"r\"\n",
                "prefijo",
            ),
            (
                "[[chat.commands]]\nname = \"x\"\naliases = [\"a b\"]\nresponse = \"r\"\n",
                "espacios",
            ),
        ] {
            let settings = assert_section_discarded(content, "chat", expected);
            assert_eq!(settings.chat, Default::default(), "{content}");
        }
    }

    #[test]
    fn overlay_settings_round_trip() {
        use syon_app::{OverlayTheme, Widget};
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let mut settings = Settings::default();
        let overlay = &mut settings.overlay;
        overlay.enabled = false;
        overlay.port = 9123;
        overlay.chat.platforms = vec![Platform::Twitch];
        overlay.chat.hide_commands = false;
        overlay.appearance.theme = OverlayTheme::Minimal;
        overlay.appearance.size = 150;
        overlay
            .widgets
            .enabled
            .retain(|w| !matches!(w, Widget::Clock | Widget::Poll));
        overlay.widgets.death_command = "muertes".into();
        overlay.widgets.shoutout_response = "Visiten {channel} en {link}".into();
        overlay.widgets.minimum_role = MinimumChatRole::Broadcaster;
        overlay.widgets.combo.min_combo = 10;
        overlay.widgets.combo.timeout_seconds = 30;
        overlay.widgets.chatters.top_count = 12;
        overlay.widgets.chatters.retained_days = 3;
        overlay.widgets.chatters.include_commands = true;
        overlay.widgets.chatters.bot_users = vec![
            ChatUserFilter {
                author_id: None,
                name: Some("nightbot".into()),
            },
            ChatUserFilter {
                author_id: Some("99".into()),
                name: None,
            },
        ];
        overlay.emote_explosion.min_emotes = 4;
        overlay.emote_explosion.particles = 40;
        overlay.emote_explosion.platforms = vec![Platform::Kick];
        store.save(&settings).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("clock_enabled = false"), "{text}");
        assert!(text.contains("shoutout_enabled = true"), "{text}");
        assert_eq!(store.load().unwrap().settings, settings);
    }

    #[test]
    fn missing_overlay_section_uses_defaults() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[logging]\nlevel = \"warn\"\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert_eq!(loaded.overlay, Default::default());
        assert!(loaded.overlay.enabled);
        assert_eq!(loaded.overlay.port, 8090);

        // Una sección incompleta conserva lo ausente.
        fs::write(
            dir.file(),
            "[overlay]\nport = 9000\n[overlay.widgets]\nclock_enabled = false\n",
        )
        .unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert_eq!(loaded.overlay.port, 9000);
        assert!(loaded.overlay.enabled);
        assert!(!loaded.overlay.widgets.is_enabled(syon_app::Widget::Clock));
        assert!(loaded.overlay.widgets.is_enabled(syon_app::Widget::Timer));
        assert_eq!(loaded.overlay.widgets.chatters.top_count, 5);
    }

    #[test]
    fn invalid_overlay_limits_discard_the_section() {
        for (content, expected) in [
            ("[overlay]\nport = 0\n", "overlay.port"),
            ("[overlay]\nport = 65536\n", "overlay.port"),
            ("[overlay]\nport = -1\n", "overlay.port"),
            ("[overlay.chat]\nplatforms = []\n", "overlay.chat.platforms"),
            (
                "[overlay.chat]\nplatforms = [\"youtube\"]\n",
                "overlay.chat.platforms",
            ),
            (
                "[overlay.appearance]\ntheme = \"neon\"\n",
                "overlay.appearance.theme",
            ),
            (
                "[overlay.appearance]\nsize = 24\n",
                "overlay.appearance.size",
            ),
            (
                "[overlay.appearance]\nsize = 201\n",
                "overlay.appearance.size",
            ),
            (
                "[overlay.widgets]\nminimum_role = \"dios\"\n",
                "overlay.widgets.minimum_role",
            ),
            (
                "[overlay.widgets]\ndeath_command = \"\"\n",
                "overlay.widgets.death_command",
            ),
            (
                "[overlay.widgets]\nscore_command = \"dos palabras\"\n",
                "overlay.widgets.score_command",
            ),
            (
                "[overlay.widgets]\ndeath_command = \"x\"\nscore_command = \"x\"\n",
                "overlay.widgets",
            ),
            (
                "[overlay.widgets.emote_combo]\nmin_combo = 1\n",
                "overlay.widgets.emote_combo.min_combo",
            ),
            (
                "[overlay.widgets.emote_combo]\nmin_combo = 101\n",
                "overlay.widgets.emote_combo.min_combo",
            ),
            (
                "[overlay.widgets.emote_combo]\ntimeout_seconds = 0\n",
                "overlay.widgets.emote_combo.timeout_seconds",
            ),
            (
                "[overlay.widgets.emote_combo]\ntimeout_seconds = 61\n",
                "overlay.widgets.emote_combo.timeout_seconds",
            ),
            (
                "[overlay.widgets.chatters]\ntop_count = 0\n",
                "overlay.widgets.chatters.top_count",
            ),
            (
                "[overlay.widgets.chatters]\ntop_count = 21\n",
                "overlay.widgets.chatters.top_count",
            ),
            (
                "[overlay.widgets.chatters]\nretained_days = 0\n",
                "overlay.widgets.chatters.retained_days",
            ),
            (
                "[overlay.widgets.chatters]\nretained_days = 8\n",
                "overlay.widgets.chatters.retained_days",
            ),
            (
                "[[overlay.widgets.chatters.bot_users]]\n",
                "overlay.widgets.chatters.bot_users",
            ),
            (
                "[overlay.emote_explosion]\nmin_emotes = 0\n",
                "overlay.emote_explosion.min_emotes",
            ),
            (
                "[overlay.emote_explosion]\nmin_emotes = 21\n",
                "overlay.emote_explosion.min_emotes",
            ),
            (
                "[overlay.emote_explosion]\nparticles = 0\n",
                "overlay.emote_explosion.particles",
            ),
            (
                "[overlay.emote_explosion]\nparticles = 101\n",
                "overlay.emote_explosion.particles",
            ),
            (
                "[overlay.emote_explosion]\nplatforms = []\n",
                "overlay.emote_explosion.platforms",
            ),
            (
                "[overlay.emote_explosion]\nplatforms = [\"mixer\"]\n",
                "overlay.emote_explosion.platforms",
            ),
        ] {
            let settings = assert_section_discarded(content, "overlay", expected);
            assert_eq!(settings.overlay, Default::default(), "{content}");
        }
    }

    #[test]
    fn overlay_limits_accept_their_exact_bounds() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "[overlay]\nport = 65535\n[overlay.appearance]\nsize = 25\n[overlay.widgets.emote_combo]\nmin_combo = 100\ntimeout_seconds = 60\n[overlay.widgets.chatters]\ntop_count = 20\nretained_days = 1\n[overlay.emote_explosion]\nmin_emotes = 20\nparticles = 100\n",
        )
        .unwrap();
        let overlay = TomlSettingsStore::new(dir.file())
            .load()
            .unwrap()
            .settings
            .overlay;
        assert_eq!(overlay.port, 65535);
        assert_eq!(overlay.appearance.size, 25);
        assert_eq!(overlay.widgets.combo.min_combo, 100);
        assert_eq!(overlay.widgets.chatters.retained_days, 1);
        assert_eq!(overlay.emote_explosion.particles, 100);
    }

    #[test]
    fn una_seccion_invalida_no_afecta_a_las_demas_ni_se_aplica_a_medias() {
        let content = "[logging]\nlevel = \"debug\"\n\n[kick]\nenabled = true\nchannel = \"ana\"\nchannel_id = \"x\"\n\n[twitch]\nenabled = false\n\n[tts]\nqueue_size = 500\n";
        let dir = TempDir::new();
        fs::write(dir.file(), content).unwrap();
        let load = TomlSettingsStore::new(dir.file()).load().unwrap();
        // Kick y tts se descartan enteras: `enabled` y `channel`, válidos, tampoco se aplican.
        assert_eq!(load.settings.kick, KickSettings::default());
        assert_eq!(load.settings.tts, Default::default());
        assert_eq!(load.settings.logging.level, LogLevel::Debug);
        assert!(!load.settings.twitch.enabled);
        assert_eq!(load.warnings.len(), 2, "{:?}", load.warnings);
        assert!(
            load.warnings[0].contains("[kick]") && load.warnings[0].contains("kick.channel_id")
        );
        assert!(load.warnings[1].contains("[tts]") && load.warnings[1].contains("tts.queue_size"));
    }

    #[test]
    fn un_archivo_valido_no_produce_avisos() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[tts]\nqueue_size = 5\n").unwrap();
        let load = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert!(load.warnings.is_empty());
        assert_eq!(load.settings.tts.queue_size, 5);
    }

    #[test]
    fn los_ajustes_de_musica_se_guardan_y_se_leen_de_vuelta() {
        let dir = TempDir::new();
        let store = TomlSettingsStore::new(dir.file());
        let mut settings = Settings::default();
        let music = &mut settings.music;
        music.enabled = true;
        music.volume = 70;
        music.max_queue_size = 20;
        music.max_user_songs = 2;
        music.user_cooldown_seconds = 0;
        music.max_song_duration_minutes = 7;
        music.max_track_mb = 32;
        music.persist_queue = false;
        music.commands.request = "pedir".into();
        music.commands.skip = "saltar".into();
        store.save(&settings).unwrap();
        let text = fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("[music]"), "{text}");
        assert!(text.contains("max_track_mb = 32"), "{text}");
        assert!(text.contains("[music.commands]"), "{text}");
        assert!(text.contains("sr = \"pedir\""), "{text}");
        assert_eq!(store.load().unwrap().settings, settings);
    }

    #[test]
    fn sin_seccion_music_la_musica_queda_apagada_y_una_incompleta_conserva_lo_ausente() {
        let dir = TempDir::new();
        fs::write(dir.file(), "[logging]\nlevel = \"warn\"\n").unwrap();
        let loaded = TomlSettingsStore::new(dir.file()).load().unwrap().settings;
        assert_eq!(loaded.music, Default::default());
        assert!(!loaded.music.enabled);

        fs::write(
            dir.file(),
            "[music]\nenabled = true\nvolume = 0\n[music.commands]\nskip = \"next\"\n",
        )
        .unwrap();
        let load = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert!(load.warnings.is_empty(), "{:?}", load.warnings);
        let music = load.settings.music;
        assert!(music.enabled);
        assert_eq!(music.volume, 0);
        assert_eq!(music.commands.skip, "next");
        // Lo ausente conserva su valor por defecto.
        assert_eq!(music.commands.request, "sr");
        assert_eq!(music.max_queue_size, 50);
        assert_eq!(music.max_track_mb, 48);
        assert!(music.persist_queue);
    }

    #[test]
    fn los_limites_de_music_en_su_borde_pasan() {
        let dir = TempDir::new();
        fs::write(
            dir.file(),
            "[music]\nvolume = 100\nmax_queue_size = 500\nmax_user_songs = 50\n\
             user_cooldown_seconds = 3600\nmax_song_duration_minutes = 120\nmax_track_mb = 256\n",
        )
        .unwrap();
        let load = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert!(load.warnings.is_empty(), "{:?}", load.warnings);
        assert_eq!(load.settings.music.max_queue_size, 500);
        assert_eq!(load.settings.music.max_track_mb, 256);
    }

    #[test]
    fn valida_music_y_no_modifica_el_archivo_invalido() {
        for (content, expected) in [
            ("[music]\nvolume = 101\n", "music.volume"),
            ("[music]\nvolume = -1\n", "music.volume"),
            ("[music]\nmax_queue_size = 0\n", "music.max_queue_size"),
            ("[music]\nmax_queue_size = 501\n", "music.max_queue_size"),
            ("[music]\nmax_user_songs = 0\n", "music.max_user_songs"),
            ("[music]\nmax_user_songs = 51\n", "music.max_user_songs"),
            (
                "[music]\nuser_cooldown_seconds = -1\n",
                "music.user_cooldown_seconds",
            ),
            (
                "[music]\nuser_cooldown_seconds = 3601\n",
                "music.user_cooldown_seconds",
            ),
            (
                "[music]\nmax_song_duration_minutes = 0\n",
                "music.max_song_duration_minutes",
            ),
            (
                "[music]\nmax_song_duration_minutes = 121\n",
                "music.max_song_duration_minutes",
            ),
            ("[music]\nmax_track_mb = 0\n", "music.max_track_mb"),
            ("[music]\nmax_track_mb = 257\n", "music.max_track_mb"),
            ("[music]\nvolume = \"alto\"\n", "music"),
            ("[music.commands]\nsr = \"\"\n", "music.commands.sr"),
            (
                "[music.commands]\nskip = \"dos palabras\"\n",
                "music.commands.skip",
            ),
            ("[music.commands]\nskip = \"pause\"\n", "music.commands"),
            ("[music.commands]\nsong = \"SR\"\n", "music.commands"),
        ] {
            let settings = assert_section_discarded(content, "music", expected);
            assert_eq!(settings.music, Default::default(), "{content}");
        }
    }

    #[test]
    fn una_seccion_music_invalida_no_afecta_a_las_demas() {
        let content = "[music]\nvolume = 101\nenabled = true\n[overlay]\nport = 9000\n";
        let settings = assert_section_discarded(content, "music", "music.volume");
        // `enabled`, válido, tampoco se aplica: la sección se lee entera o no se lee.
        assert!(!settings.music.enabled);
        assert_eq!(settings.overlay.port, 9000);
    }

    #[test]
    fn un_comando_sin_espera_propia_hereda_la_general() {
        let dir = TempDir::new();
        std::fs::write(
            dir.file(),
            "[chat]\ncommand_cooldown_seconds = 9\n\n[[chat.commands]]\nname = \"a\"\nresponse = \"x\"\n",
        )
        .unwrap();
        let settings = TomlSettingsStore::new(dir.file()).load().unwrap();
        assert_eq!(settings.settings.chat.commands[0].cooldown_seconds, 9);
    }
}
