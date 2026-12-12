# Registro de decisiones de arquitectura (ADR)

Una decisión por archivo, escrita **antes** de implementarla. Los ADR no se
borran: si una decisión cambia, se crea otro ADR que la reemplaza y el
anterior pasa a `Reemplazada`.

Estados: `Propuesta` · `Aceptada` · `Reemplazada por ADR-NNNN` · `Descartada`.

## Ciclo de vida

Un ADR nunca se borra: cambia de estado y, si la decisión cambia, otro ADR la reemplaza.

```mermaid
stateDiagram-v2
    direction LR
    state "Reemplazada por ADR-NNNN" as Reemplazada
    [*] --> Propuesta: se escribe antes de implementar
    Propuesta --> Aceptada
    Propuesta --> Descartada
    Aceptada --> Reemplazada: otro ADR la sustituye
    Reemplazada --> [*]
    Descartada --> [*]
```


| ADR | Título | Estado |
|-----|--------|--------|
| [0001](0001-nombre-syon.md) | Nombre del proyecto: SYON | Aceptada |
| [0002](0002-lenguaje-rust.md) | Lenguaje: Rust | Aceptada |
| [0003](0003-arquitectura-hexagonal-workspace.md) | Arquitectura hexagonal en un workspace de Cargo | Aceptada |
| [0004](0004-politica-de-dependencias.md) | Política de dependencias | Aceptada |
| [0005](0005-ui-gpui-directo.md) | Interfaz: GPUI directo desde Rust | Aceptada (a validar en F9; la distribución, en el [ADR-0036](0036-gpui-kit-para-la-interfaz.md)) |
| [0006](0006-registro-de-diagnostico.md) | Registro de diagnóstico con `log`, `env_logger` y un archivo acotado | Aceptada |
| [0007](0007-bus-de-eventos.md) | Bus de eventos con un canal acotado por consumidor | Aceptada |
| [0008](0008-configuracion-toml.md) | Configuración en TOML, preferencias separadas del estado y formato propio del adaptador | Aceptada |
| [0009](0009-rutas-de-datos.md) | Rutas de datos con `etcetera`, resueltas solo en `syon-engine` | Reemplazada por ADR-0020 |
| [0010](0010-arranque-del-engine.md) | Arranque del engine y recuperación de ajustes inválidos | Aceptada |
| [0011](0011-runtime-asincrono-del-engine.md) | Runtime asíncrono propiedad del engine | Aceptada |
| [0012](0012-almacen-de-credenciales.md) | Almacén de credenciales en un archivo TOML con permisos restringidos | Aceptada |
| [0013](0013-json-tolerante-en-adaptadores.md) | JSON tolerante con `serde_json::Value` en los adaptadores de plataforma | Aceptada |
| [0014](0014-oauth-de-kick.md) | OAuth 2.1 de Kick con PKCE, callback local y cliente HTTP `reqwest` | Aceptada |
| [0015](0015-conexion-al-feed-de-kick.md) | Conexión al feed de Kick con `tokio-tungstenite` y un conector abortable | Aceptada |
| [0016](0016-oauth-y-api-de-twitch.md) | OAuth de Twitch con código de autorización, callback local y cliente mínimo de Helix | Aceptada |
| [0017](0017-conexion-a-eventsub-de-twitch.md) | Conexión a EventSub de Twitch por WebSocket con cambio de conexión sin pérdidas | Aceptada |
| [0018](0018-credenciales-de-aplicacion-incrustadas.md) | Credenciales de la aplicación incrustadas en el binario en tiempo de compilación | Aceptada |
| [0019](0019-guardado-con-esquema-mas-nuevo.md) | Un `save` no reescribe ajustes de un esquema más nuevo | Aceptada |
| [0020](0020-carpeta-personal-punto-syon.md) | Una sola carpeta `~/.SYON` para configuración, datos y caché | Aceptada |
| [0021](0021-motores-de-tts-como-procesos-externos.md) | Kokoro como único motor de TTS, como proceso externo detrás de un puerto | Reemplazada por ADR-0025 y ADR-0030 |
| [0022](0022-reproduccion-de-audio-con-rodio.md) | Reproducción de la voz con `rodio`, detrás del puerto `AudioPlayer` | Aceptada |
| [0023](0023-almacen-sqlite-para-recompensas.md) | SQLite para las asociaciones de recompensas | Aceptada |
| [0024](0024-biblioteca-sqlite-para-recompensas.md) | Biblioteca de SQLite para las recompensas: `rusqlite` con `bundled` | Aceptada |
| [0025](0025-sherpa-onnx-integrado.md) | Integrar Sherpa-ONNX y empaquetar Kokoro | Aceptada (la elección de Kokoro la sustituye el ADR-0030) |
| [0026](0026-servidor-de-overlays.md) | Servidor de overlays: Axum, un WebSocket por tema, token y medios por identificador | Aceptada |
| [0027](0027-dependencias-del-servidor-de-overlays.md) | Dependencias del servidor de overlays: Axum, Hyper, Hyper-util y Subtle | Aceptada |
| [0028](0028-un-valor-invalido-descarta-solo-su-seccion.md) | Un valor inválido de `settings.toml` descarta solo su sección | Aceptada |
| [0029](0029-cliente-propio-de-youtube-para-la-musica.md) | Cliente propio de YouTube para la música, sin yt-dlp ni navegador | Aceptada |
| [0030](0030-supertonic-3-sustituye-a-kokoro.md) | Supertonic-3 sustituye a Kokoro como motor de TTS | Aceptada |
| [0031](0031-reproduccion-de-musica-con-rodio-y-symphonia.md) | Reproducción de música con `rodio` y `symphonia`, detrás del puerto `MusicPlayer` | Aceptada |
| [0032](0032-tui-interactiva-con-ratatui-y-crossterm.md) | TUI interactiva en el binario con `ratatui` y `crossterm` | Aceptada |
| [0033](0033-licencia-gpl-3-0-or-later.md) | SYON se publica bajo GPL-3.0-or-later | Aceptada |
| [0034](0034-listado-de-recompensas-de-las-plataformas.md) | Listado de las recompensas de puntos de las plataformas detrás del puerto `RewardCatalog` | Aceptada |
| [0035](0035-webhooks-salientes-con-hmac-y-reqwest.md) | Webhooks salientes con firma `hmac` y entrega propia sobre `reqwest` | Aceptada |
| [0036](0036-gpui-kit-para-la-interfaz.md) | Interfaz: GPUI Kit como distribución de GPUI, en el crate `syon-ui` | Aceptada (a validar con el spike de F9) |
| [0037](0037-motor-de-javascript-para-el-reproductor-incrustado.md) | Motor de JavaScript (`rquickjs`) para el reproductor incrustado de YouTube | Aceptada |
| [0038](0038-icono-del-ejecutable-en-windows.md) | Icono del ejecutable en Windows con `embed-resource` | Propuesta |
| [0039](0039-textos-de-la-interfaz-con-rust-i18n.md) | Textos de la interfaz con `rust-i18n`, español primero | Reemplazada por ADR-0040 |
| [0040](0040-textos-de-la-interfaz-con-fluent.md) | Textos de la interfaz con Fluent, como Sonora | Propuesta |
| [0041](0041-recursos-de-la-aplicacion-en-assets.md) | Recursos de la aplicación en `assets/`, en la raíz | Aceptada |
| [0042](0042-imagenes-de-emotes-en-disco.md) | Imágenes de emotes descargadas a disco por un adaptador | Propuesta |
| [0043](0043-avatares-de-usuarios-en-sqlite.md) | Avatares de los usuarios del chat en `avatars.sqlite3` | Aceptada |
| [0044](0044-preferencias-de-la-interfaz-y-carpeta-de-temas.md) | Preferencias de la interfaz en `[ui]` y temas en una carpeta `themes` | Aceptada |
| [0045](0045-conexion-por-plataforma-y-reconexion-automatica.md) | Conexión por plataforma desde Ajustes y reconexión automática | Aceptada |
| [0046](0046-solver-de-yt-dlp-ejs.md) | Solver de yt-dlp/ejs para el script del reproductor de YouTube | Aceptada |
| [0047](0047-voces-descargables.md) | Voces descargables de Supertonic-3 | Propuesto |

Para crear uno nuevo: copiar [0000-plantilla.md](0000-plantilla.md), usar el
siguiente número libre y añadir la fila a esta tabla en el mismo commit.
