use super::*;
use crate::test_support::PLAYER_SCRIPT as SCRIPT;

/// Un script sin `signatureTimestamp`.
const EMPTY: &str = "var x = 1; function y(){ return 2 }";

#[test]
fn el_signature_timestamp_se_lee_con_dos_puntos_o_con_igual() {
    assert_eq!(find_signature_timestamp(SCRIPT), Some(20123));
    assert_eq!(find_signature_timestamp("a.sts=19999,b"), Some(19999));
    assert_eq!(find_signature_timestamp("lasts:12345"), None);
    assert_eq!(find_signature_timestamp("signatureTimestamp:12"), None);
    assert_eq!(find_signature_timestamp(EMPTY), None);
}

#[test]
fn el_identificador_del_reproductor_sale_de_la_pagina_con_barras_escapadas_o_no() {
    assert_eq!(
        player_id_from(
            r#"var s="https:\/\/www.youtube.com\/s\/player\/ab12cd34\/www-widgetapi.vflset\/x.js""#
        ),
        Some("ab12cd34".into())
    );
    assert_eq!(
        player_id_from("src=/s/player/0A1b2C3d/base.js"),
        Some("0a1b2c3d".into())
    );
    assert_eq!(player_id_from("player/zzzzzzzz/x"), None);
    assert_eq!(player_id_from("player/ab12/x"), None);
    assert_eq!(player_id_from("nada"), None);
}

#[tokio::test]
async fn cargar_el_script_lo_prepara_y_lee_su_timestamp() {
    let script = PlayerScript::load(Solver::STUB, SCRIPT.to_owned()).await;
    assert_eq!(script.failure(), None);
    assert_eq!(script.signature_timestamp(), Some(20123));
}

#[tokio::test]
async fn un_script_que_el_solver_no_entiende_lo_dice_y_no_resuelve_firmas() {
    let script = PlayerScript::load(Solver::STUB, "BROKEN".to_owned()).await;
    assert!(
        script
            .failure()
            .is_some_and(|reason| reason.contains("unexpected structure")),
        "{:?}",
        script.failure()
    );
    let error = script.solve(Some("abc"), None).await.unwrap_err();
    assert!(
        matches!(&error, TrackSourceError::Unavailable(text)
            if text.contains("no se pudo preparar el script")),
        "{error:?}"
    );
    // Sin firma que descifrar, un `n` que no se puede reescribir no impide usar la dirección.
    assert_eq!(
        script.solve(None, Some("abc")).await.unwrap(),
        Solved::default()
    );
}

#[tokio::test]
async fn la_firma_y_n_se_resuelven_juntas() {
    let script = PlayerScript::load(Solver::STUB, SCRIPT.to_owned()).await;
    let solved = script.solve(Some("abcdef"), Some("abc")).await.unwrap();
    assert_eq!(
        solved,
        Solved {
            signature: Some("fedcba".into()),
            n: Some("abcX".into())
        }
    );
    assert_eq!(script.solve(None, None).await.unwrap(), Solved::default());
}

#[tokio::test]
async fn un_n_que_no_se_pudo_reescribir_no_estropea_la_firma() {
    let script = PlayerScript::load(Solver::STUB, SCRIPT.to_owned()).await;
    let solved = script.solve(Some("abc"), Some("BOOM")).await.unwrap();
    assert_eq!(solved.signature.as_deref(), Some("cba"));
    assert_eq!(solved.n, None);
    // La marca con que las funciones de `n` de YouTube dicen que fallaron tampoco se da por buena.
    let solved = script
        .solve(None, Some("enhanced_except_ab"))
        .await
        .unwrap();
    assert_eq!(solved.n, None);
}

#[tokio::test]
async fn una_firma_que_no_se_pudo_descifrar_es_un_error() {
    let script = PlayerScript::load(Solver::STUB, SCRIPT.to_owned()).await;
    let error = script.solve(Some("BOOM"), None).await.unwrap_err();
    assert!(
        matches!(&error, TrackSourceError::Unavailable(text)
            if text.contains("no se pudo descifrar la firma")),
        "{error:?}"
    );
}

#[tokio::test]
async fn la_memoria_recuerda_el_identificador_y_el_script_de_un_solo_reproductor() {
    let store = ScriptStore::default();
    assert_eq!(store.fresh_player_id(), None);
    store.set_player_id("aaaaaaaa".into());
    assert_eq!(store.fresh_player_id().as_deref(), Some("aaaaaaaa"));
    assert!(store.script_of("aaaaaaaa").is_none());
    let script = Arc::new(PlayerScript::load(Solver::STUB, EMPTY.to_owned()).await);
    store.set_script("aaaaaaaa".into(), Arc::clone(&script));
    assert!(store.script_of("aaaaaaaa").is_some());
    assert!(store.script_of("bbbbbbbb").is_none());
    store.set_script("bbbbbbbb".into(), script);
    assert!(
        store.script_of("aaaaaaaa").is_none(),
        "el script anterior se suelta"
    );
}
