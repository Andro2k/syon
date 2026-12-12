use crate::ui_settings::UiSettings;

/// Versión actual del esquema de `settings.toml`.
pub const SCHEMA_VERSION: u32 = 1;

/// Ajustes persistentes del usuario. Modelo plano, sin formato de archivo: cada
/// adaptador de [`SettingsStore`](crate::SettingsStore) traduce a su propio formato.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Versión del esquema con el que se escribieron los ajustes.
    pub schema_version: u32,
    /// Ajustes del registro de diagnóstico.
    pub logging: LoggingSettings,
    /// Ajustes de la conexión a Kick.
    pub kick: KickSettings,
    /// Ajustes de la conexión a Twitch.
    pub twitch: TwitchSettings,
    /// Ajustes de comandos, filtros y antispam del chat.
    pub chat: ChatSettings,
    /// Ajustes de la voz (TTS).
    pub tts: TtsSettings,
    /// Ajustes de la música (F7).
    pub music: MusicSettings,
    /// Ajustes del servidor de overlays y sus widgets (F6).
    pub overlay: OverlaySettings,
    /// Preferencias de la interfaz: tema, idioma y segundo plano (ADR-0044).
    pub ui: UiSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            logging: LoggingSettings::default(),
            kick: KickSettings::default(),
            twitch: TwitchSettings::default(),
            chat: ChatSettings::default(),
            tts: TtsSettings::default(),
            music: MusicSettings::default(),
            overlay: OverlaySettings::default(),
            ui: UiSettings::default(),
        }
    }
}

/// Ajustes del registro de diagnóstico.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoggingSettings {
    /// Nivel mínimo que se escribe en el archivo de log.
    pub level: LogLevel,
}

/// Ajustes de la conexión a Kick. Por defecto la plataforma está desactivada y sin canal.
/// Aquí no van el `client_id` ni el `client_secret` de la aplicación: no son ajustes de la
/// persona (ver ADR-0018).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KickSettings {
    /// Si el engine debe conectar con Kick al arrancar las plataformas.
    pub enabled: bool,
    /// Nombre (slug) del canal que se escucha. Vacío significa que no hay canal elegido.
    pub channel: String,
    /// Id numérico del canal. Junto con `chatroom_id` hace que la conexión no dependa de consultar a
    /// Kick, que a veces responde 403; aun así se comprueba una vez y se avisa si no coinciden.
    pub channel_id: Option<u64>,
    /// Id numérico de la sala de chat. Solo se usa si `channel_id` también está definido.
    pub chatroom_id: Option<u64>,
}

/// Ajustes de la conexión a Twitch. Por defecto la plataforma está desactivada.
///
/// No hay canal: SYON escucha el del usuario que inicia sesión. Tampoco van aquí el `client_id` ni
/// el `client_secret` de la aplicación (ver ADR-0018).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TwitchSettings {
    /// Si el engine debe conectar con Twitch al arrancar las plataformas.
    pub enabled: bool,
}

/// Configuración de automatización del chat. Sin comandos configurados permanece inerte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSettings {
    /// Prefijo que inicia un comando.
    pub prefix: String,
    /// Comandos disponibles.
    pub commands: Vec<ChatCommand>,
    /// Usuarios que no pueden activar comandos, por id o nombre.
    pub ignored_users: Vec<ChatUserFilter>,
    /// Frases que deben aparecer para permitir comandos.
    pub required_phrases: Vec<String>,
    /// Frases que impiden ejecutar comandos.
    pub blocked_phrases: Vec<String>,
    /// Ventana en segundos para descartar mensajes repetidos.
    pub duplicate_window_seconds: u64,
    /// Espera de los comandos guardados sin `cooldown_seconds` propio (anteriores a la espera por comando).
    pub command_cooldown_seconds: u64,
    /// Enfriamiento entre respuestas idénticas por plataforma.
    pub response_cooldown_seconds: u64,
    /// Intervalo mínimo en segundos entre respuestas por plataforma.
    pub platform_interval_seconds: u64,
}

impl Default for ChatSettings {
    fn default() -> Self {
        Self {
            prefix: "!".into(),
            commands: Vec::new(),
            ignored_users: Vec::new(),
            required_phrases: Vec::new(),
            blocked_phrases: Vec::new(),
            duplicate_window_seconds: 10,
            command_cooldown_seconds: 5,
            response_cooldown_seconds: 5,
            platform_interval_seconds: 1,
        }
    }
}

/// Ajustes de la voz. Por defecto todo está apagado: ni se sintetiza ni se lee el chat.
#[derive(Debug, Clone, PartialEq)]
pub struct TtsSettings {
    /// Enciende la voz.
    pub enabled: bool,
    /// Lee en voz alta el chat que pase el filtro.
    pub read_chat: bool,
    /// Antepone el nombre del autor a lo leído.
    pub read_author: bool,
    /// Lee también lo que escribe la cuenta con la que SYON inició sesión. Lo que SYON mismo envía al chat
    /// (respuestas de comandos, shoutouts, mensajes de la consola) no se lee nunca, y un mensaje de origen
    /// desconocido tampoco.
    pub read_own_messages: bool,
    /// Plataformas cuyo chat se lee; vacío permite todas.
    pub platforms: Vec<syon_domain::Platform>,
    /// Nivel mínimo del autor para que se lea su mensaje.
    pub min_role: MinimumChatRole,
    /// Usuarios cuyos mensajes no se leen, por id o nombre.
    pub ignored_users: Vec<ChatUserFilter>,
    /// Largo máximo de lo leído, en caracteres.
    pub max_chars: usize,
    /// Frases que esperan turno; con la cola llena se descarta la más antigua.
    pub queue_size: usize,
    /// Plazo en segundos para sintetizar una frase.
    pub timeout_seconds: u64,
    /// Voz, velocidad y pasos de Supertonic-3 (ADR-0030).
    pub supertonic: TtsSupertonicSettings,
    /// Reproducción del audio.
    pub audio: TtsAudioSettings,
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            read_chat: false,
            read_author: false,
            read_own_messages: false,
            platforms: Vec::new(),
            min_role: MinimumChatRole::Everyone,
            ignored_users: Vec::new(),
            max_chars: 200,
            queue_size: 8,
            timeout_seconds: 20,
            supertonic: TtsSupertonicSettings::default(),
            audio: TtsAudioSettings::default(),
        }
    }
}

/// Ajustes del motor Supertonic-3 integrado (ADR-0030).
#[derive(Debug, Clone, PartialEq)]
pub struct TtsSupertonicSettings {
    /// Número de voz de estilo: de 0 a 9 las que trae el modelo y de 10 a 49 las descargables (ADR-0047).
    /// El defecto es la 5, que eligió el autor al oír las diez.
    pub voice: u32,
    /// Velocidad de habla, de 0.5 a 2.0; 1.0 es la normal.
    pub speed: f32,
    /// Pasos de difusión, de 4 a 16: más pasos dan más calidad y tardan más.
    pub steps: u32,
}

impl TtsSupertonicSettings {
    /// Voz por defecto: la 5, elegida por el autor el 2026-12-04 al oír las diez.
    pub const DEFAULT_VOICE: u32 = 5;
    /// Voz más alta que se puede elegir: las diez del modelo más las cuarenta descargables.
    pub const MAX_VOICE: u32 = 49;
    /// Pasos por defecto, provisionales hasta oír la diferencia.
    pub const DEFAULT_STEPS: u32 = 8;
    /// Menos pasos que este no se admiten.
    pub const MIN_STEPS: u32 = 4;
    /// Más pasos que este no se admiten.
    pub const MAX_STEPS: u32 = 16;
}

impl Default for TtsSupertonicSettings {
    fn default() -> Self {
        Self {
            voice: Self::DEFAULT_VOICE,
            speed: 1.0,
            steps: Self::DEFAULT_STEPS,
        }
    }
}

/// Ajustes de la reproducción de la voz.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TtsAudioSettings {
    /// Volumen del reproductor, entre 0.0 y 1.0.
    pub volume: f32,
}

impl Default for TtsAudioSettings {
    fn default() -> Self {
        Self { volume: 1.0 }
    }
}

/// Ajustes de la música (diseño 011). Por defecto está apagada: ni suena nada ni se leen los
/// comandos de música del chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusicSettings {
    /// Enciende la música.
    pub enabled: bool,
    /// Volumen inicial, de 0 a 100.
    pub volume: u8,
    /// Pistas que pueden esperar a la vez, sin contar la que suena.
    pub max_queue_size: usize,
    /// Pistas de una misma persona entre las que esperan y la que suena.
    pub max_user_songs: usize,
    /// Segundos que debe esperar una persona entre dos peticiones; cero lo desactiva.
    pub user_cooldown_seconds: u64,
    /// Minutos máximos de una pista pedida desde el chat.
    pub max_song_duration_minutes: u64,
    /// Megabytes máximos de una pista, que se lee entera a memoria.
    pub max_track_mb: u64,
    /// Guarda la cola al cerrar para recuperarla al abrir.
    pub persist_queue: bool,
    /// Nombres de los comandos de chat, sin el prefijo.
    pub commands: MusicCommandNames,
}

impl Default for MusicSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            volume: 50,
            max_queue_size: 50,
            max_user_songs: 3,
            user_cooldown_seconds: 30,
            max_song_duration_minutes: 10,
            max_track_mb: 48,
            persist_queue: true,
            commands: MusicCommandNames::default(),
        }
    }
}

/// Nombres de los comandos de música del chat, sin el prefijo de `[chat]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusicCommandNames {
    /// Pide una canción por búsqueda o por enlace.
    pub request: String,
    /// Salta la pista que suena.
    pub skip: String,
    /// Dice qué suena.
    pub song: String,
    /// Pausa la música.
    pub pause: String,
    /// Reanuda la música.
    pub resume: String,
    /// Dice las posiciones de la cola de quien escribe, o la de una posición.
    pub playlist: String,
    /// Dice o cambia el volumen.
    pub volume: String,
}

impl Default for MusicCommandNames {
    fn default() -> Self {
        Self {
            request: "sr".into(),
            skip: "skip".into(),
            song: "song".into(),
            pause: "pause".into(),
            resume: "resume".into(),
            playlist: "playlist".into(),
            volume: "volume".into(),
        }
    }
}

/// Ajustes del servidor de overlays (diseño 009). Por defecto está encendido en el puerto 8090 con los
/// once widgets activos. El token no es un ajuste: vive en su propio archivo.
#[derive(Debug, Clone, PartialEq)]
pub struct OverlaySettings {
    /// Si `syon run` arranca el servidor.
    pub enabled: bool,
    /// Puerto local, de 1 a 65535.
    pub port: u16,
    /// Overlay de chat.
    pub chat: OverlayChatSettings,
    /// Tema y tamaño por defecto de las páginas.
    pub appearance: OverlayAppearanceSettings,
    /// Los once widgets y sus comandos.
    pub widgets: OverlayWidgetsSettings,
    /// Explosión de emotes.
    pub emote_explosion: OverlayExplosionSettings,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 8090,
            chat: OverlayChatSettings::default(),
            appearance: OverlayAppearanceSettings::default(),
            widgets: OverlayWidgetsSettings::default(),
            emote_explosion: OverlayExplosionSettings::default(),
        }
    }
}

/// Ajustes del overlay de chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayChatSettings {
    /// Plataformas cuyo chat se muestra; nunca vacío.
    pub platforms: Vec<syon_domain::Platform>,
    /// Oculta los mensajes que son comandos.
    pub hide_commands: bool,
}

impl Default for OverlayChatSettings {
    fn default() -> Self {
        Self {
            platforms: vec![syon_domain::Platform::Kick, syon_domain::Platform::Twitch],
            hide_commands: true,
        }
    }
}

/// Tema visual de las páginas de overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverlayTheme {
    /// Fondo oscuro.
    #[default]
    Dark,
    /// Fondo claro.
    Light,
    /// Sin fondo ni adornos.
    Minimal,
}

/// Apariencia por defecto; cada URL puede cambiarla con `?theme=` y `?size=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayAppearanceSettings {
    /// Tema visual.
    pub theme: OverlayTheme,
    /// Tamaño en porcentaje, de 25 a 200.
    pub size: u16,
}

impl Default for OverlayAppearanceSettings {
    fn default() -> Self {
        Self {
            theme: OverlayTheme::Dark,
            size: 100,
        }
    }
}

/// Qué widgets están activos y cómo se controlan por chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayWidgetsSettings {
    /// Widgets activos, sin repetir y en el orden de [`Widget::ALL`](crate::Widget::ALL).
    pub enabled: Vec<crate::Widget>,
    /// Comando de la mención a otro canal, sin prefijo.
    pub shoutout_command: String,
    /// Respuesta que el comando manda al chat; admite `{channel}` y `{link}`.
    pub shoutout_response: String,
    /// Comando para probar el combo de emotes.
    pub combo_command: String,
    /// Comando del contador de muertes.
    pub death_command: String,
    /// Comando del marcador.
    pub score_command: String,
    /// Comando del top de chatters.
    pub chatters_command: String,
    /// Comando del temporizador.
    pub timer_command: String,
    /// Comando del cronómetro.
    pub stopwatch_command: String,
    /// Nivel mínimo para usar los comandos de los widgets.
    pub minimum_role: MinimumChatRole,
    /// Combo de emotes.
    pub combo: OverlayComboSettings,
    /// Top de chatters.
    pub chatters: OverlayChattersSettings,
}

impl OverlayWidgetsSettings {
    /// Si el widget está activo.
    pub fn is_enabled(&self, widget: crate::Widget) -> bool {
        self.enabled.contains(&widget)
    }
}

impl Default for OverlayWidgetsSettings {
    fn default() -> Self {
        Self {
            enabled: crate::Widget::ALL.to_vec(),
            shoutout_command: "shoutout".into(),
            shoutout_response: "Pasen por el canal de {channel}: {link}".into(),
            combo_command: "combo".into(),
            death_command: "death".into(),
            score_command: "score".into(),
            chatters_command: "topchatters".into(),
            timer_command: "timer".into(),
            stopwatch_command: "cronometro".into(),
            minimum_role: MinimumChatRole::Moderator,
            combo: OverlayComboSettings::default(),
            chatters: OverlayChattersSettings::default(),
        }
    }
}

/// Ajustes del combo de emotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayComboSettings {
    /// Repeticiones del mismo emote para que haya combo, de 2 a 100.
    pub min_combo: u32,
    /// Segundos máximos entre repeticiones, de 1 a 60.
    pub timeout_seconds: u64,
}

impl Default for OverlayComboSettings {
    fn default() -> Self {
        Self {
            min_combo: 3,
            timeout_seconds: 5,
        }
    }
}

/// Ajustes del top diario de chatters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayChattersSettings {
    /// Cuántos se muestran, de 1 a 20.
    pub top_count: usize,
    /// Días UTC que se conservan, de 1 a 7.
    pub retained_days: u8,
    /// Cuenta también los mensajes que son comandos.
    pub include_commands: bool,
    /// Usuarios que no cuentan por ser bots, por id o nombre; ninguno por defecto.
    pub bot_users: Vec<ChatUserFilter>,
}

impl Default for OverlayChattersSettings {
    fn default() -> Self {
        Self {
            top_count: 5,
            retained_days: 7,
            include_commands: false,
            bot_users: Vec::new(),
        }
    }
}

/// Ajustes de la explosión de emotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayExplosionSettings {
    /// Emotes mínimos en un mensaje para dispararla, de 1 a 20.
    pub min_emotes: u32,
    /// Partículas que dibuja, de 1 a 100.
    pub particles: u32,
    /// Plataformas que la disparan; nunca vacío.
    pub platforms: Vec<syon_domain::Platform>,
}

impl Default for OverlayExplosionSettings {
    fn default() -> Self {
        Self {
            min_emotes: 1,
            particles: 15,
            platforms: vec![syon_domain::Platform::Kick, syon_domain::Platform::Twitch],
        }
    }
}

/// Comando de texto y sus restricciones de uso.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatCommand {
    /// Nombre principal del comando.
    pub name: String,
    /// Nombres alternativos.
    pub aliases: Vec<String>,
    /// Texto de respuesta con sustituciones literales admitidas.
    pub response: String,
    /// Si el comando está habilitado.
    pub enabled: bool,
    /// Plataformas de origen que pueden activar el comando; vacío permite todas.
    pub platforms: Vec<syon_domain::Platform>,
    /// Roles que pueden usarlo; vacío significa todos. El broadcaster siempre puede.
    pub allowed_roles: Vec<MinimumChatRole>,
    /// Expresión regular que lo activa en cualquier parte del mensaje, en lugar del nombre y los alias.
    pub pattern: Option<String>,
    /// Segundos que un mismo usuario espera para repetir el comando; 0 no hace esperar.
    pub cooldown_seconds: u64,
}

/// Usuario excluido por id estable o por nombre visible normalizado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatUserFilter {
    /// Identificador de plataforma opcional.
    pub author_id: Option<String>,
    /// Nombre visible opcional.
    pub name: Option<String>,
}

/// Nivel mínimo requerido para activar un comando.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MinimumChatRole {
    /// Cualquier autor identificable.
    #[default]
    Everyone,
    /// Suscriptor o superior.
    Subscriber,
    /// VIP o superior.
    Vip,
    /// Moderador o superior.
    Moderator,
    /// Solo broadcaster.
    Broadcaster,
}

/// Nivel de detalle del registro. `Info` es el valor por defecto porque el texto
/// completo del chat solo se registra en `Debug`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogLevel {
    /// Solo errores.
    Error,
    /// Errores y avisos.
    Warn,
    /// Funcionamiento normal.
    #[default]
    Info,
    /// Detalle para diagnosticar problemas.
    Debug,
    /// Máximo detalle.
    Trace,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_ajustes_por_defecto_usan_el_esquema_actual_y_nivel_info() {
        let settings = Settings::default();
        assert_eq!(settings.schema_version, SCHEMA_VERSION);
        assert_eq!(settings.logging.level, LogLevel::Info);
    }

    #[test]
    fn la_musica_esta_apagada_por_defecto_con_los_valores_del_diseno() {
        let music = Settings::default().music;
        assert!(!music.enabled);
        assert_eq!(music.volume, 50);
        assert_eq!(music.max_queue_size, 50);
        assert_eq!(music.max_user_songs, 3);
        assert_eq!(music.user_cooldown_seconds, 30);
        assert_eq!(music.max_song_duration_minutes, 10);
        assert_eq!(music.max_track_mb, 48);
        assert!(music.persist_queue);
        assert_eq!(music.commands.request, "sr");
        assert_eq!(music.commands.playlist, "playlist");
    }

    #[test]
    fn twitch_esta_desactivado_por_defecto() {
        assert!(!Settings::default().twitch.enabled);
    }

    #[test]
    fn kick_esta_desactivado_y_sin_canal_por_defecto() {
        let kick = Settings::default().kick;
        assert!(!kick.enabled);
        assert!(kick.channel.is_empty());
        assert_eq!(kick.channel_id, None);
        assert_eq!(kick.chatroom_id, None);
    }

    #[test]
    fn chat_por_defecto_no_ejecuta_comandos_y_aplica_limites_conservadores() {
        let chat = ChatSettings::default();
        assert_eq!(chat.prefix, "!");
        assert!(chat.commands.is_empty());
        assert_eq!(chat.command_cooldown_seconds, 5);
        assert_eq!(chat.response_cooldown_seconds, 5);
        assert_eq!(chat.platform_interval_seconds, 1);
        assert_eq!(chat.duplicate_window_seconds, 10);
    }

    #[test]
    fn la_voz_esta_apagada_por_defecto_con_los_limites_del_diseno() {
        let tts = TtsSettings::default();
        assert!(!tts.enabled);
        assert!(!tts.read_chat);
        assert!(!tts.read_author);
        assert!(!tts.read_own_messages);
        assert!(tts.platforms.is_empty());
        assert_eq!(tts.min_role, MinimumChatRole::Everyone);
        assert!(tts.ignored_users.is_empty());
        assert_eq!(tts.max_chars, 200);
        assert_eq!(tts.queue_size, 8);
        assert_eq!(tts.timeout_seconds, 20);
        assert_eq!(tts.supertonic.voice, 5);
        assert_eq!(tts.supertonic.speed, 1.0);
        assert_eq!(tts.supertonic.steps, 8);
        assert_eq!(tts.audio.volume, 1.0);
        assert_eq!(Settings::default().tts, tts);
    }

    #[test]
    fn el_overlay_esta_encendido_en_el_8090_con_los_once_widgets() {
        let overlay = Settings::default().overlay;
        assert!(overlay.enabled);
        assert_eq!(overlay.port, 8090);
        assert_eq!(overlay.widgets.enabled.len(), 11);
        assert!(
            crate::Widget::ALL
                .iter()
                .all(|w| overlay.widgets.is_enabled(*w))
        );
        assert_eq!(overlay.widgets.minimum_role, MinimumChatRole::Moderator);
        assert_eq!(overlay.appearance.theme, OverlayTheme::Dark);
        assert_eq!(overlay.appearance.size, 100);
        assert_eq!(overlay.widgets.combo.min_combo, 3);
        assert_eq!(overlay.widgets.chatters.top_count, 5);
        assert_eq!(overlay.widgets.chatters.retained_days, 7);
        assert!(overlay.widgets.chatters.bot_users.is_empty());
        assert!(!overlay.widgets.chatters.include_commands);
        assert_eq!(overlay.emote_explosion.particles, 15);
        assert!(overlay.chat.hide_commands);
    }

    #[test]
    fn rol_minimo_tiene_niveles_distintos_y_everyone_por_defecto() {
        assert_eq!(MinimumChatRole::default(), MinimumChatRole::Everyone);
        let roles = [
            MinimumChatRole::Everyone,
            MinimumChatRole::Subscriber,
            MinimumChatRole::Vip,
            MinimumChatRole::Moderator,
            MinimumChatRole::Broadcaster,
        ];
        for (index, role) in roles.iter().enumerate() {
            assert_eq!(roles[index], *role);
        }
    }
}
