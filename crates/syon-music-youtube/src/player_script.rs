//! El script del reproductor de YouTube (diseño 011, D10, y ADR-0046).
//!
//! Los clientes que devuelven la firma cifrada (`signatureCipher`) y un parámetro de ralentización
//! `n` por reescribir (TV Samsung y el embebido) necesitan el script del reproductor, que YouTube
//! cambia cada pocas semanas. Este módulo no lo interpreta: lo preprocesa el solver de yt-dlp/ejs
//! ([`crate::solver`]) una vez por reproductor, y de él solo se lee aquí el `signatureTimestamp`
//! que YouTube pide en la petición. El resultado se recuerda por identificador de reproductor
//! para no repetir el trabajo caro hasta que YouTube publique otro.
//!
//! Lo que no se pueda preparar no es un fallo de este módulo: [`PlayerScript`] anota por qué, el
//! cliente lo dice con un error claro y se recuerda igualmente para no insistir.

use crate::solver::Solver;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use syon_app::TrackSourceError;

/// Cuánto tiempo se fía el cliente del identificador del reproductor que averiguó.
const PLAYER_ID_TTL: Duration = Duration::from_secs(60 * 60);
/// Marca con que las funciones de `n` de YouTube dicen que fallaron en lugar de lanzar un error.
const NSIG_FAILURE_MARK: &str = "enhanced_except";

/// Lo que se pudo preparar de un script del reproductor.
#[derive(Debug)]
pub(crate) struct PlayerScript {
    solver: Solver,
    /// `signatureTimestamp`, que YouTube pide en la petición del reproductor para devolver una
    /// firma que este script sepa descifrar.
    signature_timestamp: Option<u64>,
    /// El script preprocesado por el solver, o por qué no se pudo.
    prepared: Result<Arc<str>, String>,
}

/// Lo que se resolvió de una dirección de audio.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Solved {
    /// La firma descifrada, si se pidió.
    pub(crate) signature: Option<String>,
    /// El parámetro `n` reescrito, si se pidió y se pudo.
    pub(crate) n: Option<String>,
}

impl PlayerScript {
    /// Prepara el texto de un script: lee su `signatureTimestamp` y lo preprocesa con el solver.
    /// Lo segundo es pesado (segundos y cientos de megabytes), así que va fuera del runtime.
    pub(crate) async fn load(solver: Solver, source: String) -> Self {
        let signature_timestamp = find_signature_timestamp(&source);
        let prepared = tokio::task::spawn_blocking(move || solver.preprocess(&source))
            .await
            .unwrap_or_else(|_| Err("el motor de JavaScript se detuvo".to_owned()))
            .map(Arc::from);
        Self {
            solver,
            signature_timestamp,
            prepared,
        }
    }

    pub(crate) fn signature_timestamp(&self) -> Option<u64> {
        self.signature_timestamp
    }

    /// Por qué no se pudo preparar el script, si no se pudo.
    pub(crate) fn failure(&self) -> Option<&str> {
        self.prepared.as_ref().err().map(String::as_str)
    }

    /// Descifra la firma y reescribe el `n` de una dirección de audio, en una sola pasada del
    /// solver. Sin la firma la dirección no sirve, y eso es un error; un `n` que no se pudo
    /// reescribir solo se registra: YouTube ralentizará o rechazará la dirección, y entonces el
    /// cliente pasa al siguiente.
    pub(crate) async fn solve(
        &self,
        signature: Option<&str>,
        n: Option<&str>,
    ) -> Result<Solved, TrackSourceError> {
        if signature.is_none() && n.is_none() {
            return Ok(Solved::default());
        }
        let prepared = match &self.prepared {
            Ok(prepared) => Arc::clone(prepared),
            Err(reason) if signature.is_some() => {
                return Err(unavailable(&format!(
                    "no se pudo preparar el script del reproductor: {reason}"
                )));
            }
            Err(reason) => {
                log::warn!("música: no se pudo reescribir el parámetro n: {reason}");
                return Ok(Solved::default());
            }
        };
        let solver = self.solver;
        let signatures: Vec<String> = signature.map(str::to_owned).into_iter().collect();
        let ns: Vec<String> = n.map(str::to_owned).into_iter().collect();
        let solutions = tokio::task::spawn_blocking(move || {
            let signatures: Vec<&str> = signatures.iter().map(String::as_str).collect();
            let ns: Vec<&str> = ns.iter().map(String::as_str).collect();
            solver.solve(&prepared, &signatures, &ns)
        })
        .await
        .map_err(|_| unavailable("el motor de JavaScript se detuvo"))?
        .map_err(|reason| unavailable(&format!("el script del reproductor falló: {reason}")))?;

        let mut solved = Solved::default();
        if let Some(signature) = signature {
            let found = solutions
                .signatures
                .map_err(|reason| unavailable(&format!("no se pudo descifrar la firma: {reason}")))?
                .get(signature)
                .cloned()
                .filter(|found| !found.is_empty());
            solved.signature =
                Some(found.ok_or_else(|| unavailable("la firma descifrada salió vacía"))?);
        }
        if let Some(n) = n {
            match solutions.ns {
                Ok(found) => match found.get(n) {
                    Some(found) if !found.is_empty() && !found.contains(NSIG_FAILURE_MARK) => {
                        solved.n = Some(found.clone());
                    }
                    _ => {
                        log::warn!("música: el script del reproductor no transformó el parámetro n")
                    }
                },
                Err(reason) => {
                    log::warn!("música: no se pudo reescribir el parámetro n: {reason}");
                }
            }
        }
        Ok(solved)
    }
}

fn unavailable(message: &str) -> TrackSourceError {
    TrackSourceError::Unavailable(message.to_owned())
}

/// Lo que se recuerda del reproductor actual de YouTube, en memoria: su identificador (una hora) y
/// su script ya leído, con lo que falte. Cambiar de identificador suelta el script anterior.
#[derive(Debug, Default)]
pub(crate) struct ScriptStore {
    state: Mutex<StoreState>,
}

#[derive(Debug, Default)]
struct StoreState {
    player_id: Option<(Instant, String)>,
    script: Option<(String, Arc<PlayerScript>)>,
}

impl ScriptStore {
    /// El identificador del reproductor, si se averiguó hace menos de [`PLAYER_ID_TTL`].
    pub(crate) fn fresh_player_id(&self) -> Option<String> {
        let state = self.state.lock().ok()?;
        let (at, id) = state.player_id.as_ref()?;
        (at.elapsed() < PLAYER_ID_TTL).then(|| id.clone())
    }

    pub(crate) fn set_player_id(&self, id: String) {
        if let Ok(mut state) = self.state.lock() {
            state.player_id = Some((Instant::now(), id));
        }
    }

    /// El script ya leído de ese reproductor, si es el que se recuerda.
    pub(crate) fn script_of(&self, player_id: &str) -> Option<Arc<PlayerScript>> {
        let state = self.state.lock().ok()?;
        let (id, script) = state.script.as_ref()?;
        (id == player_id).then(|| Arc::clone(script))
    }

    pub(crate) fn set_script(&self, player_id: String, script: Arc<PlayerScript>) {
        if let Ok(mut state) = self.state.lock() {
            state.script = Some((player_id, script));
        }
    }
}

/// El identificador del reproductor (ocho caracteres hexadecimales) que dice la página
/// `iframe_api`: aparece en la ruta `…/s/player/<id>/…`, con las barras escapadas o sin escapar.
pub(crate) fn player_id_from(page: &str) -> Option<String> {
    for (at, _) in page.match_indices("player") {
        let rest = &page[at + "player".len()..];
        let rest = rest
            .strip_prefix("\\/")
            .or_else(|| rest.strip_prefix('/'))?;
        let id = rest.get(..8)?;
        let after = rest.get(8..)?;
        if id.bytes().all(|b| b.is_ascii_hexdigit())
            && (after.starts_with('/') || after.starts_with("\\/"))
        {
            return Some(id.to_ascii_lowercase());
        }
    }
    None
}

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// `signatureTimestamp` o `sts` seguidos de `:` o `=` y de un número de al menos cuatro cifras.
fn find_signature_timestamp(source: &str) -> Option<u64> {
    for marker in ["signatureTimestamp", "sts"] {
        for (at, _) in source.match_indices(marker) {
            let before_ok = at == 0 || !is_ident(source.as_bytes()[at - 1]);
            if !before_ok {
                continue;
            }
            let rest = source[at + marker.len()..].trim_start_matches([' ', '"']);
            let Some(rest) = rest.strip_prefix([':', '=']) else {
                continue;
            };
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if digits.len() >= 4
                && let Ok(value) = digits.parse()
            {
                return Some(value);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
