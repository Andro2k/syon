# syon-music-youtube

Adaptador de la fuente de música de SYON (F7, [diseño 011](../../docs/designs/011-musica-y-playlists.md),
[ADR-0029](../../docs/adr/0029-cliente-propio-de-youtube-para-la-musica.md)). Implementa el puerto `TrackSource` de
`syon-app` con un cliente propio de YouTube: busca una pista por texto, consulta un vídeo por su identificador y lee su
audio entero **en memoria**. No usa `yt-dlp` ni un navegador y no escribe ningún archivo.

## Cómo se conecta

El crate solo habla con YouTube, y solo con una lista fija de hosts que se comprueba en cada petición, en cada
redirección y en cada dirección de audio que llega dentro de una respuesta.

### Búsqueda, consulta y audio

```mermaid
flowchart LR
    port["TrackSource<br/>syon-app"]:::app
    subgraph crate["syon-music-youtube"]
        client["YoutubeClient"]:::adp
        hosts["HostPolicy<br/>lista fija de hosts"]:::adp
        parse["parse<br/>interpreta las respuestas"]:::adp
        profiles["profiles<br/>nombres y versiones del cliente"]:::adp
    end
    subgraph yt["YouTube"]
        api["youtube.com/youtubei/v1<br/>search y player"]:::ext
        media["*.googlevideo.com<br/>audio AAC por rangos"]:::ext
    end
    port --> client
    client --> hosts
    client --> parse
    client --> profiles
    client -->|"POST JSON"| api
    client -->|"GET con Range"| media
    classDef app fill:#e1f5ff,stroke:#0288d1,color:#000
    classDef adp fill:#fff3e0,stroke:#f57c00,color:#000
    classDef ext fill:#f3e5f5,stroke:#8e24aa,color:#000
```

- **`search`** pide la búsqueda con el perfil de la web y toma el primer vídeo que tenga duración; un directo no la tiene
  y se salta.
- **`lookup`** y **`open`** piden el reproductor con el primero de los clientes de `PLAYER_CLIENTS` (`profiles.rs`: VISIONOS, IOS_PRODUCER, TVHTML5 de Samsung y WEB_EMBEDDED_PLAYER). Si uno responde que no se puede reproducir (por ejemplo `LOGIN_REQUIRED`) o algo ilegible, prueba el siguiente; un vídeo que no existe, uno demasiado grande o un fallo de red no cambian con el cliente y no lo prueban. Si ninguno sirve, el error es el del primero, con el motivo que da YouTube, y los de todos quedan en el registro. Las direcciones de audio se piden con el `User-Agent` del cliente que las dio. Si el servidor de audio rechaza la dirección (403, 404 o 410) antes del primer byte, el cliente no sirve y se pasa al siguiente; a mitad de descarga se renueva una vez con el mismo cliente. El estado HTTP del rechazo queda en el registro. El registro dice, por pista, qué cliente dio el audio (`info`) y por qué falló cada uno de los que no (`warn`), incluidos los fallos que cortan la búsqueda de otro cliente (vídeo no encontrado, demasiado grande o error de red).
  La petición del reproductor lleva, como las de un cliente real, un `cpn` al azar y el `playbackContext` (el cliente embebido añade ahí su `signatureTimestamp`). Un 4xx del reproductor (salvo el 429) lo da ese cliente a ese vídeo y deja paso al siguiente; un 5xx, el 429 y los fallos de red cortan la búsqueda.
  Antes de pedir el reproductor, el cliente pide un identificador de visitante a `youtube.com/sw.js_data`, lo recuerda y se presenta con él en el contexto y en `X-Goog-Visitor-Id`. El contexto del cliente lleva también su `userAgent` y `utcOffsetMinutes`, como el de un cliente real. Si el reproductor exige sesión y trae otro visitante, lo adopta y repite la petición una vez. Si no consigue visitante, pide el audio sin él.
  `open` elige el audio AAC en MP4
  con dirección directa y lo lee por rangos de 1 MiB, con `Origin`, `Referer` y `Accept-Encoding: identity`, con tres intentos por rango. Si la dirección caduca (403, 404 o
  410) la pide de nuevo una vez y sigue desde donde iba.
- El tope de bytes (`max_track_mb` de los ajustes) se aplica dos veces: sobre el tamaño anunciado, antes de descargar, y
  sobre lo que de verdad llega.
- Las pruebas usan un servidor HTTP local y no tocan la red. **Los perfiles de `profiles.rs` (versiones de julio de
  2026, los que usa Sonora como referencia de ideas) no se han contrastado con YouTube real desde SYON.** En los dos
  intentos del autor con los perfiles anteriores (2026-12-05) la búsqueda funcionó; ANDROID_VR respondió «confirma que
  no eres un bot» (`LOGIN_REQUIRED`) e IOS entregó direcciones pero el servidor de audio rechazó la descarga, lo que
  suele indicar que exige un PO token. Ninguno de los dos está ya en la lista.

## Cuando YouTube cambia

Los nombres y versiones con que el cliente se presenta están solo en `profiles.rs`. Si YouTube deja de servir direcciones
directas de audio, el chat recibe un error claro (`TrackSourceError::Unavailable`) y no un fallo mudo; la salida
estructural es el motor de JavaScript del [ADR-0029](../../docs/adr/0029-cliente-propio-de-youtube-para-la-musica.md).

### El script del reproductor y el solver de JavaScript

Los clientes que necesitan el script del reproductor (TV Samsung y WEB_EMBEDDED_PLAYER, los marcados con `ciphered` en `profiles.rs`) reciben las direcciones con la firma
cifrada (`signatureCipher`) y un parámetro `n` por reescribir. Para ellos, `YoutubeClient` baja la página `iframe_api`
(de donde sale el identificador del reproductor) y la variante de televisión de su script. `solver.rs` lo preprocesa
**una vez por reproductor** con el solver de yt-dlp/ejs (`assets/ejs/`, [ADR-0046](../../docs/adr/0046-solver-de-yt-dlp-ejs.md)),
que tarda unos segundos y pide cientos de megabytes, y después resuelve la firma y `n` de cada pista en una sola
pasada. `player_script.rs` guarda el resultado por identificador, incluso si falló, y no se vuelve a pedir hasta que
YouTube cambie de reproductor; solo le lee el `signatureTimestamp`. `js.rs` es el motor (`rquickjs`): uno nuevo por
llamada, en un hilo propio, sin funciones de red ni de archivos y con tope de memoria, de pila y de tiempo.

Se probó con un script real antiguo de YouTube (ni este ni los actuales están en el repositorio): `SYON_TEST_PLAYER=<ruta>
cargo test -p syon-music-youtube -- --ignored solver_real`. **No se ha contrastado con YouTube real** (P66); las pruebas
normales usan un solver de mentira (`Solver::STUB`). Si YouTube sigue pidiendo sesión o un PO token, el cliente lo dice
en el error y la decisión es D5 del diseño 011.

