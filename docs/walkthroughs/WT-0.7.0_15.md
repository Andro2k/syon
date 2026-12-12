# WT-0.7.0_15

## Contexto

Tras [WT-0.7.0_14](WT-0.7.0_14.md) quedaba el paso 2 de la opción B de P66 (y de P97): el cliente embebido dependía de una
lectura del script del reproductor por búsqueda de texto que nunca se contrastó con un script real, y TV Samsung (otro
cliente sin PO token en la referencia de ideas, [ADR-0037](../adr/0037-motor-de-javascript-para-el-reproductor-incrustado.md))
no estaba en la lista porque necesita el mismo descifrado. El log del autor del 2026-12-11 mostró pistas en que VISIONOS
recibe un 403 del servidor de audio y los clientes de reserva no las rescatan.

Base: los cinco parches de WT-0.7.0_14 aplicados sobre `664fa37`. Sin acceso a YouTube desde el entorno.

## Cambios

- **Solver** ([ADR-0046](../adr/0046-solver-de-yt-dlp-ejs.md)): `assets/ejs/` lleva sin tocar `core.min.js` y `lib.min.js` de
  `yt-dlp-ejs` 0.9.0, con licencia, procedencia y sumas. `solver.rs` preprocesa el script una vez por reproductor y resuelve
  la firma y `n` de cada pista en una sola pasada.
- **Motor** (`js.rs`): ahora es `eval` con topes explícitos (512 MB, 16 MB de pila, 90 s) en un hilo propio de 64 MB.
- **Script** (`player_script.rs`): se queda con el `signatureTimestamp`, la memoria por reproductor y `solve`. Salen unas
  500 líneas de búsqueda por texto y sus pruebas. La ruta del script es la variante de televisión.
- **TV Samsung** (`profiles.rs`, `client.rs`): nuevo cliente antes del embebido; `is_embedded` pasa a `needs_script`.
- Documentación: ADR-0046, nota en ADR-0037 y en `docs/deps.md`, README del crate y de `assets/ejs/`.

## Parches

0001 reserva el frente; 0002 solver y motor; 0003 TV Samsung; 0004 este cierre.

## Archivos afectados

`crates/syon-music-youtube/` (`src/`, `assets/ejs/`, `README.md`), `docs/adr/` (0046, 0037 y el índice), `docs/deps.md`,
`docs/estado.md` y este walkthrough.

## Verificación

Ejecutado: `cargo fmt --all --check`, `cargo clippy -p syon-music-youtube --all-targets --locked -- -D warnings`,
`cargo test -p syon-music-youtube --locked` (87 pruebas, una ignorada) y `cargo xtask docs-check`. La prueba ignorada
(`SYON_TEST_PLAYER`) se ejecutó con un `player.js` real de 2022 (0,8 MB, de los datos de prueba de node-ytdl-core): el solver
resolvió `n` y la firma y tardó unos 5 s en el perfil de desarrollo. No se contrastó el resultado con una solución conocida.
No ejecutado: `cargo xtask verify`, `cargo deny` y `cargo machete` (los ejecuta el autor; no hay crates nuevos).

## Riesgos conocidos

- Los scripts actuales son más grandes: preprocesar puede tardar decenas de segundos y pedir cientos de megabytes. El primer
  audio por un cliente cifrado paga ese coste una vez por reproductor y por sesión; si pesa demasiado, el siguiente paso es
  guardar el script preprocesado en disco.
- Se ejecuta en el motor el script entero de YouTube. La defensa es el aislamiento, no la selección de lo que corre.
- Cada cliente cifrado intenta averiguar el identificador del script si el anterior falló.
- Sigue sin contrastarse con YouTube real (P66): los valores de TV Samsung imitan a la referencia de ideas.

## Qué falta

Con los parches de WT-0.7.0_14 y de este aplicados, reproducir las pistas que daban 403 y copiar `syon.log`: dirá qué cliente
sirvió o por qué falló cada uno, y cuánto tardó el script en prepararse. Los pasos 3 y 4 de P97 (sesión y PO token) solo si ese
registro los pide.

## Firma

Firmado: Claude-B · 2026-12-12 · base 664fa37 con WT-0.7.0_14 aplicado · parches 0001 a 0004 · concluido
