# syon-tts-supertonic

Adaptador del puerto `TtsEngine` de [`syon-app`](../syon-app/README.md) para Supertonic-3 integrado mediante
`sherpa-onnx`: sintetiza el texto y devuelve un WAV (ver [ADR-0030](../../docs/adr/0030-supertonic-3-sustituye-a-supertonic.md),
[diseño 012](../../docs/designs/012-tts-supertonic-3.md) y [ADR-0025](../../docs/adr/0025-sherpa-onnx-integrado.md)).

## Cómo se conecta

La voz recorre dos adaptadores: este carga `OfflineTts` dentro de SYON y el de reproducción hace sonar el WAV.

```mermaid
flowchart LR
    chat(["Mensaje de chat"]):::ext
    subgraph engine["syon-engine (tts.rs)"]
        worker["cola · filtros · límites<br/>trabajador del TTS"]:::eng
    end
    set1["[tts.supertonic]<br/>voz · velocidad · pasos"]:::app
    set2["[tts.audio]<br/>volumen"]:::app
    supertonic["SupertonicEngine<br/>syon-tts-supertonic"]:::adp
    wav[("WAV en la carpeta del engine")]:::ext
    rodio["RodioPlayer<br/>syon-tts-rodio"]:::adp
    dev(["Dispositivo de audio"]):::ext
    chat --> worker
    set1 --> supertonic
    set2 --> rodio
    worker -->|"TtsEngine::synthesize"| supertonic
    supertonic -->|"generate_with_config dentro del proceso"| wav
    supertonic -->|"AudioClip"| worker
    worker -->|"AudioPlayer::play"| rodio
    wav -->|"lee y decodifica"| rodio
    rodio --> dev
    worker -->|"borra el WAV al terminar"| wav
    style supertonic stroke-width:4px

    classDef dom fill:#e9d8fd,stroke:#6b46c1,color:#1a202c
    classDef app fill:#bee3f8,stroke:#2b6cb0,color:#1a202c
    classDef adp fill:#c6f6d5,stroke:#2f855a,color:#1a202c
    classDef eng fill:#feebc8,stroke:#c05621,color:#1a202c
    classDef bin fill:#e2e8f0,stroke:#4a5568,color:#1a202c
    classDef ext fill:#fed7d7,stroke:#c53030,color:#1a202c
    classDef todo fill:#f7fafc,stroke:#718096,color:#1a202c,stroke-dasharray:5 5
```

El trabajador vive en `syon-engine` (`tts.rs`): crea este motor con la carpeta del modelo (`resources/tts/supertonic-multi-lang-v1_0` junto al ejecutable o, si ahí no está completo, `models/supertonic-multi-lang-v1_0` dentro de la carpeta de caché), hace la cola, los filtros y los límites, reproduce con `RodioPlayer` y borra el WAV al terminar. Los ajustes salen de `[tts]` en `settings.toml` (ver `syon-storage-toml`). El nodo con borde grueso es este crate.

Colores: morado, dominio · azul, puertos de `syon-app` · verde, adaptadores · naranja, engine · gris, binario · rojo, sistemas externos.


## Qué hace

- Implementa `TtsEngine` con `SupertonicEngine::new(&TtsSupertonicSettings, &model_dir)` y `with_timeout` para el plazo de síntesis (`[tts] timeout_seconds`, que cuenta para el mensaje entero; 20 s por defecto en el adaptador).
- Exige en la carpeta del modelo `duration_predictor.int8.onnx`, `text_encoder.int8.onnx`, `vector_estimator.int8.onnx`, `vocoder.int8.onnx`, `tts.json`, `unicode_indexer.bin` y `voice.bin` (`MODEL_FILES`). Si falta uno, o no hay carpeta, devuelve `TtsError::NotAvailable`.
- Carga `OfflineTts` una vez, en CPU con dos hilos, y lo reutiliza para todos los mensajes.
- Toma la voz (0 a 49, ver abajo), la velocidad (0,5 a 2,0) y los pasos (4 a 16) de `[tts.supertonic]`; lo que esté fuera de rango vuelve a su valor por defecto. Pide el español con `extra = {"lang": "es"}` en `GenerationConfig`, que es un `HashMap<String, serde_json::Value>`.
- Convierte en palabras españolas los enteros, con o sin puntos de millar (`1.250` y `1250` pasan a «mil doscientos cincuenta»); los decimales, los porcentajes y las horas se dejan al modelo.
- Sintetiza frase a frase (se divide por `.`, `!`, `?` y saltos de línea, y los trozos largos se parten en un máximo de caracteres), con una llamada a `generate_with_config` por trozo. Entre llamadas comprueba la cancelación y el plazo, así que cancelar cuesta como mucho una frase. El callback devuelve `false` en cuanto se cancela, aunque con Supertonic no recorta el bloque en curso.
- Une las muestras con una pausa corta, una constante provisional que el autor afina al oír, y las escribe de una vez con `sherpa_onnx::write` en un `.wav.part` que renombra al terminar: nadie ve un WAV a medias, y si se cancela o vence el plazo no queda ni `.wav` ni `.part`.
- Ejecuta la síntesis en `spawn_blocking`, sin frenar el runtime asíncrono. Si se suelta el future o vence el plazo, la tarea nativa se detiene antes de la frase siguiente.

## Voces

`VoiceLibrary` reúne las diez voces del modelo (0 a 9: `F1`…`F5`, `M1`…`M5`) y cuarenta descargables (10 a 49: `P00`…`P39`, [ADR-0047](../../docs/adr/0047-voces-descargables.md)). La descarga se comprueba por tamaño, SHA-256 y forma. Como `sherpa-onnx` solo lee las voces al cargar el modelo, con voces descargadas se escribe un `bank.bin` de cincuenta en la carpeta de voces y el motor recarga antes de la frase siguiente.

## Qué no hace

- No reproduce el audio ni borra el WAV que entrega: eso es del reproductor y del engine.
- No instala ni descarga el modelo ni las bibliotecas nativas (sí las voces extra): los aporta el paquete, que `cargo xtask bundle-tts` verifica por tamaño y SHA-256, incluido el texto de la licencia OpenRAIL-M.
- No registra el texto leído.
- No hace cola ni limita el ritmo: un solo trabajador del engine llama a `synthesize` una vez cada vez.
- No reproduce mientras sintetiza: el audio de un mensaje se entrega entero, así que un mensaje largo espera a que se sinteticen todas sus frases (`[tts] max_chars` acota la espera).
- No convierte ordinales, fechas ni números romanos: se leen como los lea el modelo.
- Los valores por defecto los eligió el autor al oír las voces: la voz 5, con los 8 pasos y la pausa de 0,25 s provisionales de partida ([P49](../../docs/estado.md)).

## Enlace nativo

Enlaza `sherpa-onnx` en modo compartido: para compilar y para ejecutar las pruebas hacen falta `sherpa-onnx-c-api` y `onnxruntime`. La CI las baja del release oficial con versión y SHA-256 fijados y las indica con `SHERPA_ONNX_LIB_DIR` ([WT-0.6.0_07](../../docs/walkthroughs/WT-0.6.0_07.md)).

## Pruebas

Las pruebas normales no necesitan el modelo: cubren la conversión de cifras con pruebas de tabla, la división en frases y trozos, que el constructor rechaza un modelo no instalado o con cualquiera de los siete archivos ausente, el saneado de los ajustes, la configuración de cada llamada (voz, velocidad, pasos e idioma), la pausa entre frases, la cancelación y el plazo, y que la publicación del WAV quita el parcial o, si se cancela, no deja nada.

Hay una prueba con el modelo real, ignorada por defecto: síntesis, plazo vencido y ningún `.wav` ni `.part` residual.

```text
SYON_SUPERTONIC_MODEL_DIR=<carpeta del modelo> cargo test -p syon-tts-supertonic -- --ignored
```

Oír la voz real y contrastarla en Windows queda a cargo del autor.
