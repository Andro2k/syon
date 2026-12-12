# WT-0.7.0_14

## Contexto

Tras [WT-0.7.0_13](WT-0.7.0_13.md) sonaron pistas de YouTube, pero el log del autor (2026-12-11, `syon.log`) mostró dos
fallos:

- `música: se salta una pista: el audio de la pista supera el máximo de 48 MB`: un límite de SYON
  (`crates/syon-app/src/music_source.rs`), no de YouTube. Una pista larga (en AAC, 48 MiB son unos 50 minutos a 128 kbps
  y unos 25 a 256 kbps) se descarta. **No se cambia aquí**: subir el límite o leer en continuo es una decisión de
  diseño.
- Tres pistas con `el servidor de audio rechazó al cliente VISIONOS con 403`, cada una dos veces, y después
  `YouTube rechazó la descarga del audio (403)`. Del resto de clientes (IOS_PRODUCER y el embebido) el registro no decía
  nada: sus fallos `NotFound`, `TooLarge` o `Network` cortaban la búsqueda sin registrarse.

Comparando con Sonora (referencia de ideas, [ADR-0037](../adr/0037-motor-de-javascript-para-el-reproductor-incrustado.md);
no se copió código) salen dos diferencias más con el log delante: el contexto del cliente no llevaba `userAgent` ni
`utcOffsetMinutes`, y cualquier estado HTTP de la API se tomaba por un error de red.

Base: `664fa37` (punta de `ui/design-system`). Sin acceso a YouTube desde el entorno: **solo con el servidor local**.

## Cambios

- **Registro** (`client.rs`): cada cliente que falla se registra con su nombre, incluidos los fallos que cortan la
  búsqueda, y un `info` dice qué cliente dio el audio de cada pista. No cambia ningún comportamiento.
- **Contexto** (`profiles.rs`): el cliente manda `userAgent` y `utcOffsetMinutes: 0`, como Sonora.
- **Pasar al siguiente cliente con un 4xx** (`client.rs`): un `ApiError` interno conserva el estado HTTP; el 4xx de la
  petición `player` (salvo el 429) pasa a `Unavailable` y se prueba el siguiente cliente. El 5xx, el 429 y los fallos de
  transporte siguen cortando. La búsqueda no cambia.
- `README.md` del crate al día. Sin dependencias nuevas.

## Parches

0001 reserva el frente; 0002 registro; 0003 contexto del cliente; 0004 4xx; 0005 este cierre.

## Archivos afectados

`crates/syon-music-youtube/` (`src/client.rs`, `src/profiles.rs`, `README.md`), `docs/estado.md` y este walkthrough.

## Verificación

Ejecutado: `cargo fmt --all`, `cargo clippy -p syon-music-youtube --all-targets --locked -- -D warnings` y
`cargo test -p syon-music-youtube --locked` (86 pruebas).
No ejecutado: `cargo xtask docs-check`, `cargo xtask verify`, `cargo deny` y `cargo machete` (los ejecuta el autor).

## Riesgos conocidos

- El `userAgent` en el contexto es una hipótesis del 403 de VISIONOS: coincide con lo que hace Sonora, pero no se ha
  contrastado con YouTube real. Puede que no baste.
- Con el 4xx pasando al siguiente cliente, una pista puede tardar más en fallar (hasta tres peticiones de `player`).
- El cliente embebido sigue leyendo el script por texto, sin contrastar con un script real, y TV Samsung no está en la
  lista: ambos dependen del solver de JavaScript (P97, paso 2).

## Qué falta

Con los parches aplicados, reproducir las pistas que daban 403 y copiar `syon.log`: las líneas `música: el cliente ...`
dicen qué cliente sirvió o por qué falló cada uno. Según eso, P97.

## Firma

Firmado: Claude-B · 2026-12-12 · base 664fa37 · parches 0001 a 0005 · concluido
