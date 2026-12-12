# Solver de yt-dlp/ejs

Dos archivos de JavaScript que **no se editan a mano**: se copian tal cual del paquete
[`yt-dlp-ejs` 0.9.0](https://pypi.org/project/yt-dlp-ejs/) (código de [yt-dlp/ejs](https://github.com/yt-dlp/ejs)),
que yt-dlp usa para resolver los dos desafíos del script del reproductor de YouTube: la firma (`sig`) y el
parámetro de ralentización (`n`). Los carga `src/solver.rs` en el motor acotado de `src/js.rs`
([ADR-0046](../../../../docs/adr/0046-solver-de-yt-dlp-ejs.md)).

| Archivo | Qué es | SHA-256 |
|---------|--------|---------|
| `core.min.js` | El solver (`jsc`): preprocesa el script y resuelve los desafíos | `0d53402acfb7633a0cef0f7721a4c6afcaf535e69b9929b3735cd91d86b4d304` |
| `lib.min.js` | Las bibliotecas que el solver necesita: meriyah 7.4.2 (ISC) y astring 1.9.0 (MIT), empaquetadas | `e6fe4b2737342acc9d89fa5f92d396327f70e4eb440502559dd10698db4eeb92` |

`LICENSE` es la del paquete (Unlicense, dominio público). `lib.min.js` lleva en su cabecera las licencias y los
autores de meriyah y astring: se conserva sin tocar.

## Actualizar

1. `pip download yt-dlp-ejs --no-deps` y extraer `yt_dlp_ejs/yt/solver/core.min.js` y `lib.min.js` del `.whl`.
2. Copiarlos aquí, actualizar la versión y las sumas de esta tabla, y probar con un script real:
   `SYON_TEST_PLAYER=<ruta del script> cargo test -p syon-music-youtube -- --ignored solver_real`.
