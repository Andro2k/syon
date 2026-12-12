//! El solver de yt-dlp/ejs (ADR-0046): preprocesa el script del reproductor de YouTube y resuelve
//! con él los dos desafíos que el reproductor pide, la firma (`sig`) y el parámetro de
//! ralentización (`n`).
//!
//! Los dos archivos de JavaScript son los de `assets/ejs/`, copiados sin tocar del paquete
//! `yt-dlp-ejs`. Se ejecutan en el motor acotado de [`crate::js`]. El trabajo es de dos pasos
//! porque el primero es el caro: [`Solver::preprocess`] transforma el script entero (segundos) y
//! [`Solver::solve`] solo evalúa el resultado y resuelve los desafíos. Quien llama recuerda el
//! resultado del primero por identificador de reproductor.

use crate::js::{self, Limits};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Hace de `require` lo que el solver pide por su nombre (`meriyah`, `astring`), que `lib.min.js`
/// deja en la global `lib`, y de `structuredClone` lo que QuickJS no trae.
const SHIM: &str = r#"
function require(name) {
  const found = (lib?.lib ?? lib)[name];
  if (!found) { throw "Missing library: " + name; }
  return found;
}
if (typeof structuredClone !== "function") {
  globalThis.structuredClone = function (value) { return JSON.parse(JSON.stringify(value)); };
}
"#;

/// Caracteres que se conservan de un mensaje de error del solver, que trae la pila de JavaScript.
const MAX_MESSAGE_CHARS: usize = 200;

/// Qué resolvió el solver de cada tipo de desafío: lo resuelto (desafío → solución) o por qué
/// falló. Un tipo del que no se pidió nada es un `Ok` vacío.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Solutions {
    pub(crate) signatures: Result<HashMap<String, String>, String>,
    pub(crate) ns: Result<HashMap<String, String>, String>,
}

impl Default for Solutions {
    fn default() -> Self {
        Self {
            signatures: Ok(HashMap::new()),
            ns: Ok(HashMap::new()),
        }
    }
}

/// Los scripts del solver y los topes con que se ejecutan.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Solver {
    lib: &'static str,
    core: &'static str,
    limits: Limits,
}

impl Solver {
    /// El solver de yt-dlp/ejs de `assets/ejs/`.
    pub(crate) const EJS: Self = Self {
        lib: include_str!("../assets/ejs/lib.min.js"),
        core: include_str!("../assets/ejs/core.min.js"),
        limits: Limits::SOLVER,
    };

    /// Preprocesa el script del reproductor. Devuelve el script transformado, que es lo que
    /// [`Self::solve`] necesita. Es síncrono y pesado.
    pub(crate) fn preprocess(&self, player: &str) -> Result<String, String> {
        js::eval(
            self.limits,
            &[self.lib, SHIM, self.core],
            &[("__player", player)],
            r#"jsc.default({ type: "player", player: __player, output_preprocessed: true, requests: [] }).preprocessed_player"#,
        )
    }

    /// Resuelve firmas y valores de `n` con un script ya preprocesado. Es síncrono y pesado. El
    /// fallo de todo el solver (el motor, un tope) es el `Err` de fuera; el de un tipo de
    /// desafío va dentro de [`Solutions`].
    pub(crate) fn solve(
        &self,
        prepared: &str,
        signatures: &[&str],
        ns: &[&str],
    ) -> Result<Solutions, String> {
        let mut kinds = Vec::new();
        let mut requests = Vec::new();
        if !signatures.is_empty() {
            kinds.push(Kind::Signature);
            requests.push(json!({ "type": "sig", "challenges": signatures }));
        }
        if !ns.is_empty() {
            kinds.push(Kind::N);
            requests.push(json!({ "type": "n", "challenges": ns }));
        }
        if requests.is_empty() {
            return Ok(Solutions::default());
        }
        let expression = format!(
            r#"JSON.stringify(jsc.default({{ type: "preprocessed", preprocessed_player: __prepared, requests: {} }}))"#,
            Value::Array(requests)
        );
        let out = js::eval(
            self.limits,
            &[self.lib, SHIM, self.core],
            &[("__prepared", prepared)],
            &expression,
        )?;
        parse_solutions(&out, &kinds)
    }

    /// Un solver de pruebas con la misma forma que el de verdad, sin su coste: resuelve la firma
    /// invirtiéndola y `n` añadiéndole una `X`, y falla al preprocesar un script con la palabra
    /// `BROKEN`.
    #[cfg(test)]
    pub(crate) const STUB: Self = Self {
        lib: "var lib = {};",
        core: r#"
var jsc = { default: function (input) {
  if (input.type === "player" && input.player.indexOf("BROKEN") >= 0) {
    throw new Error("unexpected structure");
  }
  var solve = function (type, challenge) {
    if (challenge === "FAIL") { return type + " no resuelto"; }
    return type === "sig" ? challenge.split("").reverse().join("") : challenge + "X";
  };
  var responses = input.requests.map(function (request) {
    if (request.challenges.indexOf("BOOM") >= 0) {
      return { type: "error", error: "no solutions: boom\n    at stack line" };
    }
    var data = {};
    request.challenges.forEach(function (c) { data[c] = solve(request.type, c); });
    return { type: "result", data: data };
  });
  var out = { type: "result", responses: responses };
  if (input.type === "player" && input.output_preprocessed) {
    out.preprocessed_player = "PREPARED(" + input.player.length + ")";
  }
  return out;
} };
"#,
        limits: Limits {
            memory: 64 * 1024 * 1024,
            js_stack: 1024 * 1024,
            time: std::time::Duration::from_secs(5),
        },
    };
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Signature,
    N,
}

/// Interpreta lo que devolvió `jsc`: una respuesta por tipo de desafío pedido, en orden.
fn parse_solutions(out: &str, kinds: &[Kind]) -> Result<Solutions, String> {
    let value: Value =
        serde_json::from_str(out).map_err(|_| "la respuesta del solver no es JSON".to_owned())?;
    let responses = value["responses"]
        .as_array()
        .filter(|responses| responses.len() == kinds.len())
        .ok_or_else(|| "la respuesta del solver no trae un resultado por desafío".to_owned())?;
    let mut solutions = Solutions::default();
    for (kind, response) in kinds.iter().zip(responses) {
        let outcome = if response["type"].as_str() == Some("result") {
            Ok(response["data"]
                .as_object()
                .map(|data| {
                    data.iter()
                        .filter_map(|(challenge, solution)| {
                            Some((challenge.clone(), solution.as_str()?.to_owned()))
                        })
                        .collect()
                })
                .unwrap_or_default())
        } else {
            Err(first_line(
                response["error"].as_str().unwrap_or("error desconocido"),
            ))
        };
        match kind {
            Kind::Signature => solutions.signatures = outcome,
            Kind::N => solutions.ns = outcome,
        }
    }
    Ok(solutions)
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_MESSAGE_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocesar_devuelve_el_script_transformado() {
        assert_eq!(
            Solver::STUB.preprocess("var a=1;").as_deref(),
            Ok("PREPARED(8)")
        );
    }

    #[test]
    fn un_script_que_el_solver_no_entiende_es_un_error_con_su_mensaje() {
        let out = Solver::STUB.preprocess("BROKEN");
        assert!(
            out.as_ref()
                .is_err_and(|text| text.contains("unexpected structure")),
            "{out:?}"
        );
    }

    #[test]
    fn resuelve_firmas_y_n_en_una_sola_pasada() {
        let solutions = Solver::STUB
            .solve("PREPARED", &["abcdef"], &["abc", "xyz"])
            .unwrap();
        assert_eq!(
            solutions.signatures.unwrap(),
            HashMap::from([("abcdef".to_owned(), "fedcba".to_owned())])
        );
        let ns = solutions.ns.unwrap();
        assert_eq!(ns["abc"], "abcX");
        assert_eq!(ns["xyz"], "xyzX");
    }

    #[test]
    fn solo_se_piden_los_tipos_que_tienen_desafios() {
        let solutions = Solver::STUB.solve("PREPARED", &[], &["abc"]).unwrap();
        assert_eq!(solutions.signatures, Ok(HashMap::new()));
        assert_eq!(solutions.ns.unwrap()["abc"], "abcX");
        assert_eq!(
            Solver::STUB.solve("PREPARED", &[], &[]).unwrap(),
            Solutions::default()
        );
    }

    #[test]
    fn el_fallo_de_un_tipo_no_estropea_el_otro() {
        let solutions = Solver::STUB.solve("PREPARED", &["BOOM"], &["abc"]).unwrap();
        assert_eq!(solutions.signatures, Err("no solutions: boom".to_owned()));
        assert_eq!(solutions.ns.unwrap()["abc"], "abcX");
    }

    #[test]
    fn una_respuesta_que_no_es_la_esperada_es_un_error() {
        assert!(parse_solutions("no es json", &[Kind::N]).is_err());
        assert!(parse_solutions(r#"{"responses":[]}"#, &[Kind::N]).is_err());
        assert!(parse_solutions(r#"{"type":"error"}"#, &[Kind::N]).is_err());
    }

    /// Con un script real de YouTube y el solver de verdad. Se ignora porque necesita el script:
    /// `SYON_TEST_PLAYER=<ruta> cargo test -p syon-music-youtube -- --ignored solver_real`.
    #[test]
    #[ignore = "necesita un script real del reproductor en SYON_TEST_PLAYER"]
    fn solver_real_resuelve_n_y_la_firma_de_un_script_de_youtube() {
        let path = std::env::var("SYON_TEST_PLAYER").expect("SYON_TEST_PLAYER");
        let player = std::fs::read_to_string(path).unwrap();
        let prepared = Solver::EJS.preprocess(&player).unwrap();
        let signature =
            "AOq0QJ8wRQIgABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let solutions = Solver::EJS
            .solve(&prepared, &[signature], &["T2xqrD1l9GaHMjN7"])
            .unwrap();
        let signatures = solutions.signatures.unwrap();
        assert_ne!(signatures[signature], signature);
        let ns = solutions.ns.unwrap();
        assert!(!ns["T2xqrD1l9GaHMjN7"].is_empty());
        assert_ne!(ns["T2xqrD1l9GaHMjN7"], "T2xqrD1l9GaHMjN7");
    }
}
