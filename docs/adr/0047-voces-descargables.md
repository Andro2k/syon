# ADR-0047: voces descargables de Supertonic-3

- Estado: Propuesto
- Fecha: 2026-12-12

## Contexto

Supertonic-3 trae diez voces (ADR-0030) y el autor quiere descargar más para probarlas. Supertone no publica más
voces prefabricadas. [supertonic-voicelab](https://github.com/franciscocarloserra/supertonic-voicelab) publica
cuarenta en el mismo formato JSON, de unos 290 KB cada una.

## Decisión

- SYON ofrece esas cuarenta voces (números 10 a 49). El catálogo va en el código con la revisión, el tamaño y el
  SHA-256 de cada archivo: lo que cambie en el repositorio de origen no llega a la aplicación.
- Se descargan una a una, a petición de la persona, a `cache/voices` dentro de `~/.SYON`.
- El adaptador las une con el `voice.bin` del modelo en un banco de cincuenta voces; no cambia el motor ni se añade
  otro.
- `reqwest` y `sha2`, que el workspace ya usaba, pasan a ser dependencias de `syon-tts-supertonic`.

## Consecuencias

- Las voces son mezclas de las del modelo y heredan la licencia OpenRAIL-M con sus restricciones de uso: entran en
  la redacción pendiente de los términos (P50). La pantalla de Voz lo dice.
- Quien las publica las evaluó en inglés; cómo suenan en español se decide al oído.
- Depende de un repositorio personal: si desaparece, las voces ya descargadas siguen funcionando y las demás no se
  pueden bajar.
- `[tts.supertonic] voice` admite 0 a 49. Una versión anterior de SYON descarta la sección `[tts]` con un número
  mayor que 9 (ADR-0028).

## Alternativas

- Voces de Piper: más variedad en español, pero es otro motor, con espeak-ng y un paquete por voz.
- Voice Builder de Supertone: voces propias de pago.
