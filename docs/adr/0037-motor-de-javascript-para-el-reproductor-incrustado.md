# ADR-0037: Motor de JavaScript (`rquickjs`) para el reproductor incrustado de YouTube

- Estado: Aceptada por el autor el 2026-12-06 al decidir D10 del [diseño 011](../designs/011-musica-y-playlists.md)
  («hagamos algo como lo que tiene Sonora»); el reparto exacto de lo que ejecuta el motor lo escribió Claude-C
- Fecha: 2026-12-06
- Nota (2026-12-12): el reparto de lo que ejecuta el motor, que aquí son dos funciones extraídas del script, lo sustituye el
  [ADR-0046](0046-solver-de-yt-dlp-ejs.md): el script entero, preprocesado por el solver de yt-dlp/ejs. El motor, `rquickjs`,
  sigue siendo el de esta decisión.

## Contexto

El contraste en vivo del parche 6 (P59, 2026-12-06) falló: con `syon music play`, con los perfiles de cliente de
`syon-music-youtube`, con los comandos del chat y con el overlay `music`, YouTube respondió siempre que hacía falta
iniciar sesión, es decir, un PO token. Ningún intento llegó al audio, así que tampoco se pudo comprobar que
`symphonia` abra el AAC real (D2).

[Sonora](https://github.com/sonorahq/sonora) (referencia de ideas, no de código, [ADR-0033](0033-licencia-gpl-3-0-or-later.md))
resuelve esto sin sesión y sin navegador oculto mientras puede: prueba primero los clientes que YouTube sirve sin PO
token y, entre ellos, el reproductor incrustado, cuyas direcciones de audio llegan **cifradas**. Para abrirlas baja el
script del reproductor de YouTube y ejecuta en un motor de JavaScript incluido en la aplicación las dos
transformaciones que el script define: la que descifra la firma y la que reescribe el parámetro de ralentización
(`n`). Si un script no se puede leer, lo recuerda y no insiste hasta que YouTube cambie de reproductor.

El diseño 011 dejó esto como D10, abierta hasta el contraste, y como parche 12 del plan. El autor lo decidió el
2026-12-06: hacer algo como lo que tiene Sonora.

## Decisión

1. **`rquickjs` `=0.14.0`, sin funciones por defecto,** en `[workspace.dependencies]` y solo en
   `syon-music-youtube`. Va exacta por ser 0.x. QuickJS es C que se compila con el compilador de C que el workspace
   ya exige para `rusqlite` con `bundled` ([ADR-0024](0024-biblioteca-sqlite-para-recompensas.md)); sin servicio
   ni programa externo.
2. **El motor solo ejecuta lo que sale del script del reproductor y solo dos funciones suyas.** Nunca el script
   entero: de él se extraen, por su forma, la función de la firma y la del parámetro `n` con lo que cada una necesita,
   y se evalúan en un motor nuevo por petición, sin ninguna función del sistema, de red ni de archivos. Cada
   evaluación tiene tope de memoria, tope de pila y un plazo por interrupción, y corre fuera del runtime asíncrono
   (`spawn_blocking`).
3. **El script se pide solo a un host de la lista fija de `hosts.rs`** (`www.youtube.com`), con la misma política que
   el resto del cliente y con un tope de bytes.
4. **Orden de clientes.** El reproductor incrustado entra en el orden de `PLAYER_CLIENTS` como el cliente que pide
   `signatureTimestamp` y resuelve las direcciones cifradas. El cliente con sesión y el navegador oculto para el PO
   token siguen fuera (D5, opción A).
5. **Memoria del script.** El resultado de leer un script (funciones extraídas, o el hecho de que no se pudo)
   se guarda en memoria por identificador del reproductor: un script ilegible no se vuelve a pedir ni a analizar
   hasta que YouTube publique otro. Nada va a disco.
6. **Sin éxito, un error claro.** Si no se puede leer el script o YouTube sigue pidiendo sesión, el chat recibe el
   motivo («no se pudo leer el script del reproductor», «YouTube exige iniciar sesión») y la cola sigue.

## Alternativas consideradas

- **`boa_engine`.** Todo en Rust, sin compilador de C, pero más lento y de compilación mucho más larga; el script de
  YouTube pesa varios MB. QuickJS es lo que usa Sonora y lo que mejor se conoce para esta tarea.
- **Un proceso externo (Node o Deno).** Añade un programa que instalar y fijar por versión (AGENTS.md pide eso para
  Python y navegadores), y entrega a otro proceso un texto que viene de la red.
- **Un navegador o webview oculto para el PO token,** como Sonora para lo que no se resuelve sin token. SYON no lo
  tiene hasta F9 y contradice la elección de D1; sigue siendo la opción C de D5 y se reabre solo si el reproductor
  incrustado tampoco sirve audio (P66).
- **No hacer nada.** Deja la música sin sonar con el estado actual de YouTube.

## Consecuencias

- Tres paquetes nuevos en `Cargo.lock` (`rquickjs`, `rquickjs-core` y `rquickjs-sys`, MIT) y su fila en
  `docs/deps.md`. No hace falta tocar `deny.toml`.
- **No se pudo contrastar con YouTube real ni con un script real de su reproductor** (este entorno no llega a
  YouTube): la extracción de las dos funciones se escribió desde el comportamiento descrito y se prueba con scripts
  sintéticos. Es la pieza más frágil de F7: YouTube cambia la forma del script sin avisar. El contraste en vivo
  del autor (P66) dirá si sirve hoy.
- **El PO token sigue sin resolverse.** Si YouTube también lo pide al reproductor incrustado, este ADR no basta y
  la decisión es la opción C de D5 (un webview de F9).
- Ejecutar el script de YouTube dentro de la aplicación es lo que hacen Sonora y yt-dlp; los términos de YouTube
  siguen siendo la verificación pendiente del autor antes de F10 (diseño 011, sección 10).
