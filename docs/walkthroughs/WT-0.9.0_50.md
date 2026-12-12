# WT-0.9.0_50: pantalla de Voz y voces descargables

## Contexto

El autor pidió la interfaz de las voces y poder descargar más para probarlas. Supertonic-3 trae diez; se añaden las
cuarenta de `supertonic-voicelab`, que usan el mismo formato ([ADR-0047](../adr/0047-voces-descargables.md),
propuesto). Base: `a7e7e4d` (`ui/design-system`). Agente: Claude-D.

## Cambios por capa

- **`syon-app`**: `VoiceEntry` y `VoiceGender`, `TtsEngine::synthesize_with_voice` y `MAX_VOICE` de 9 a 49.
- **`syon-tts-supertonic`**: `VoiceLibrary` (catálogo fijado por revisión y SHA-256, descarga, baja y banco de
  cincuenta voces) y recarga del modelo cuando cambian las voces en disco.
- **`syon-engine`**: `Engine::voices`, `preview_voice`, `stop_voice`, `save_voice` y `tts_model_installed`. La voz
  elegida se aplica a la frase siguiente.
- **`syon-ui`**: pantalla de Voz (frase de prueba, detener, voces incluidas y descargables con filtros). Se quita el
  relleno «Próximamente» del armazón.

## Archivos afectados

`crates/syon-app/src/{voice,tts,settings,lib}.rs`, `crates/syon-storage-toml/src/store.rs`,
`crates/syon-tts-supertonic/{Cargo.toml,README.md,src/{catalog,voices,engine,lib}.rs}`,
`crates/syon-engine/src/{voices,tts,engine,settings_loading,lib}.rs`,
`crates/syon-ui/src/{bridge,models,shell}.rs`, `crates/syon-ui/src/views/{voice,mod}.rs`,
`assets/i18n/es/{voice,nav}.ftl`, `docs/{deps,estado}.md`, `docs/adr/`, `Cargo.lock`.

## Verificación

Con Rust 1.100.1 en Linux:

- `cargo test -p syon-tts-supertonic -p syon-app`: 181 y 27 pruebas, 1 ignorada.
- `cargo clippy -p syon-tts-supertonic -p syon-app --all-targets -- -D warnings`.
- `cargo check -p syon-engine --all-targets` (sin ejecutar sus pruebas).
- Prueba temporal, no incluida, con el modelo real: descarga de `P00` y `P39` y síntesis con las voces 10, 49 y 5.

Sin verificar, queda para el autor: compilar y probar `syon-ui`, las pruebas de `syon-engine` y
`syon-storage-toml`, `deny`, `machete` y verlo y oírlo en Windows.

## Límites

- Con la voz apagada o sin modelo, la pantalla lo dice; no hay interruptor para activarla.
- La primera prueba carga el modelo y puede tardar; mientras tanto las demás órdenes al engine esperan.
- No hay prueba automática de `preview_voice` en el engine.
