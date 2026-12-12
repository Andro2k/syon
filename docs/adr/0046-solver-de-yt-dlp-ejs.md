# ADR-0046: Solver de yt-dlp/ejs para el script del reproductor de YouTube

- Estado: Aceptada por el autor el 2026-12-12 al pedir los pasos siguientes de la opción B de P66 («sigue con lo que
  falta»); la redacción es de Claude-B
- Fecha: 2026-12-12

## Contexto

El [ADR-0037](0037-motor-de-javascript-para-el-reproductor-incrustado.md) decidió ejecutar con `rquickjs` solo dos funciones del
script del reproductor de YouTube (la firma y el parámetro `n`), extraídas por su forma desde el texto. Esa extracción nunca se
contrastó con un script real y es lo más frágil del crate: YouTube cambia el script cada pocas semanas y la búsqueda por texto
se rompe con cada cambio. Tras el contraste de P66 (2026-12-11) sonaron pistas con VISIONOS, pero otras recibieron un 403 del
servidor de audio y los clientes de reserva, entre ellos el embebido, no las rescataron. El cliente de TV Samsung, que
[Sonora](https://github.com/sonorahq/sonora) (referencia de ideas, no de código, [ADR-0033](0033-licencia-gpl-3-0-or-later.md))
prueba también sin PO token, necesita el mismo descifrado y no estaba en la lista.

## Decisión

1. El script del reproductor se **preprocesa entero** con el solver de [yt-dlp/ejs](https://github.com/yt-dlp/ejs), el mismo
   que usa yt-dlp, en lugar de buscar en su texto. El solver analiza el script con meriyah, localiza las dos funciones sobre su
   árbol sintáctico y devuelve un script transformado que resuelve desafíos `sig` y `n`.
2. Los archivos del solver (`core.min.js` y `lib.min.js`, del paquete `yt-dlp-ejs` 0.9.0) se **copian sin tocar** a
   `crates/syon-music-youtube/assets/ejs/`, con su licencia, su procedencia y sus sumas de verificación. Se actualizan a mano,
   siguiendo el `README.md` de esa carpeta. No añaden crates al `Cargo.lock`.
3. El trabajo es de dos pasos: preprocesar (caro: segundos y cientos de megabytes) una vez por identificador de reproductor, y
   resolver los desafíos de cada pista (barato) con el resultado. El resultado se recuerda en memoria, como ya se recordaba el
   script.
4. Se lee la **variante de televisión** del script (`tv-player-ias.vflset/tv-player-ias.js`): la función `n` de la de escritorio
   dejó de resolverse fuera de un navegador, según la referencia de ideas.
5. Se añade el cliente **TV Samsung** a la lista de clientes de audio, antes del embebido, y los dos que necesitan el script se
   marcan con una propiedad propia en lugar de deducirlo de si están embebidos.
6. El motor sigue siendo `rquickjs` ([ADR-0037](0037-motor-de-javascript-para-el-reproductor-incrustado.md)), ahora con otros
   topes porque ejecuta mucho más código: 512 MB de memoria, 16 MB de pila de JavaScript y 90 s por llamada, en un hilo propio
   de 64 MB de pila. Sigue siendo un motor nuevo por llamada y sin ninguna función de red, de archivos ni del sistema.

## Consecuencias

- Se ejecuta en el motor el script entero de YouTube, que es código de la red: la defensa es el aislamiento (sin funciones del
  sistema, tope de memoria, de pila y de tiempo, un motor por llamada), no la selección de lo que se ejecuta como antes.
- Con un script real antiguo (0,8 MB) preprocesar y resolver tardó unos 4 s y no llegó a 100 MB en el perfil de desarrollo; los
  scripts actuales son mayores. El primer audio por un cliente que lo necesita puede tardar decenas de segundos; después, el
  script preparado se reutiliza durante la sesión. Preprocesar de nuevo cada pista queda descartado.
- Subir de versión el solver es una tarea de mantenimiento recurrente y manual. Si ejs deja de entender un script, el cliente lo
  dice (`no se pudo preparar el script del reproductor: …`) y se pasa al siguiente cliente.
- Las pruebas del crate usan un solver de mentira con la misma forma; la prueba con el solver y un script reales está ignorada y
  se ejecuta con `SYON_TEST_PLAYER`.
- Sigue sin contrastarse con YouTube real (P66).

## Alternativas descartadas

- **Seguir extrayendo las funciones por su forma:** es lo que ya falló en la práctica y obliga a reescribir el módulo con cada
  cambio del script.
- **Node, Deno o Bun como proceso externo:** añaden un ejecutable que el usuario tendría que instalar.
- **Copiar el solver de Sonora:** se toma del origen, yt-dlp/ejs (dominio público), no de Sonora, y se mantiene la regla de que
  Sonora es referencia de ideas.
- **Guardar el script preprocesado en disco:** se deja para cuando se mida cuánto cuesta preprocesar en el uso real.
