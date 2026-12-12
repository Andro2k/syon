//! Motor de JavaScript (QuickJS, con `rquickjs`) donde corre el solver de yt-dlp/ejs, que lee el
//! script del reproductor de YouTube para resolver la firma y el parámetro de ralentización `n`
//! (diseño 011, D10, y ADR-0046).
//!
//! Es lo único del crate que ejecuta código que viene de la red, así que se acota: un motor nuevo
//! por llamada, sin ninguna función de red, de archivos ni del sistema (QuickJS no trae ninguna
//! si no se le añade), con tope de memoria, de pila y de tiempo. Es síncrono y pesado: preprocesar
//! un script de varios megabytes tarda segundos y pide cientos de megabytes. Corre en un hilo
//! propio con pila grande, y quien lo llama desde código asíncrono lo hace con `spawn_blocking`.

use rquickjs::{Context, Ctx, Runtime};
use std::time::{Duration, Instant};

/// Topes de un motor.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Memoria máxima del motor.
    pub(crate) memory: usize,
    /// Pila máxima de JavaScript.
    pub(crate) js_stack: usize,
    /// Plazo de una llamada: pasado este tiempo el motor se interrumpe.
    pub(crate) time: Duration,
}

impl Limits {
    /// Lo que pide el solver con un script de YouTube de varios megabytes (se midió en torno a 4 s
    /// y menos de 100 MB con uno de 0,8 MB; los de ahora son mayores).
    pub(crate) const SOLVER: Self = Self {
        memory: 512 * 1024 * 1024,
        js_stack: 16 * 1024 * 1024,
        time: Duration::from_secs(90),
    };
}

/// Pila del hilo del motor: mayor que la de JavaScript, que QuickJS vigila sobre la del hilo.
const OS_STACK: usize = 64 * 1024 * 1024;
/// Caracteres que se conservan del mensaje de un fallo del motor.
const MAX_MESSAGE_CHARS: usize = 200;

/// Evalúa en un motor nuevo los `scripts` uno tras otro, define las `globals` (cadenas) y devuelve
/// el valor de `expression`, que ha de ser una cadena. El fallo trae una línea corta, sin el
/// programa ni los datos, que pueden llevar datos de la pista.
pub(crate) fn eval(
    limits: Limits,
    scripts: &[&str],
    globals: &[(&str, &str)],
    expression: &str,
) -> Result<String, String> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(OS_STACK)
            .spawn_scoped(scope, || eval_here(limits, scripts, globals, expression))
            .map_err(|_| "no se pudo crear el hilo del motor de JavaScript".to_owned())?
            .join()
            .map_err(|_| "el motor de JavaScript se detuvo".to_owned())?
    })
}

fn eval_here(
    limits: Limits,
    scripts: &[&str],
    globals: &[(&str, &str)],
    expression: &str,
) -> Result<String, String> {
    let runtime =
        Runtime::new().map_err(|_| "no se pudo crear el motor de JavaScript".to_owned())?;
    runtime.set_memory_limit(limits.memory);
    runtime.set_max_stack_size(limits.js_stack);
    let started = Instant::now();
    runtime.set_interrupt_handler(Some(Box::new(move || started.elapsed() > limits.time)));
    let context = Context::full(&runtime)
        .map_err(|_| "no se pudo crear el motor de JavaScript".to_owned())?;
    context.with(|ctx| {
        let outcome = (|| {
            for script in scripts {
                ctx.eval::<(), _>(*script)?;
            }
            for (name, value) in globals {
                ctx.globals().set(*name, *value)?;
            }
            ctx.eval::<String, _>(expression)
        })();
        outcome.map_err(|error| describe(&ctx, &error, started.elapsed() > limits.time))
    })
}

/// Una línea para el registro: si fue el plazo, lo dice; si fue una excepción de JavaScript,
/// su mensaje (que viene del script, no del espectador); si no, el error del motor.
fn describe(ctx: &Ctx<'_>, error: &rquickjs::Error, timed_out: bool) -> String {
    if timed_out {
        return "el script tardó demasiado".to_owned();
    }
    let text = if matches!(error, rquickjs::Error::Exception) {
        let caught = ctx.catch();
        caught
            .as_exception()
            .and_then(|exception| exception.message())
            .or_else(|| caught.as_string().and_then(|text| text.to_string().ok()))
            .unwrap_or_else(|| "excepción de JavaScript".to_owned())
    } else {
        error.to_string()
    };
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

    /// Topes pequeños para que las pruebas de límites sean rápidas.
    const SMALL: Limits = Limits {
        memory: 16 * 1024 * 1024,
        js_stack: 1024 * 1024,
        time: Duration::from_secs(1),
    };

    #[test]
    fn evalua_los_scripts_y_las_globales_y_devuelve_la_cadena_de_la_expresion() {
        let out = eval(
            SMALL,
            &[r#"function f(a){return a.split("").reverse().join("")}"#],
            &[("arg", "abc")],
            "f(arg)",
        );
        assert_eq!(out.as_deref(), Ok("cba"));
    }

    #[test]
    fn una_expresion_que_no_es_una_cadena_es_un_error_y_no_un_panico() {
        assert!(eval(SMALL, &[], &[], "1 + 1").is_err());
        assert!(eval(SMALL, &["var x = 1;"], &[], "f(1)").is_err());
    }

    #[test]
    fn una_excepcion_de_javascript_trae_su_mensaje() {
        let out = eval(
            SMALL,
            &[],
            &[],
            r#"(function(){ throw new Error("fallo claro") })()"#,
        );
        assert!(
            out.as_ref().is_err_and(|text| text.contains("fallo claro")),
            "{out:?}"
        );
        let out = eval(SMALL, &[], &[], r#"(function(){ throw "texto suelto" })()"#);
        assert!(
            out.as_ref()
                .is_err_and(|text| text.contains("texto suelto")),
            "{out:?}"
        );
    }

    #[test]
    fn un_script_que_no_compila_es_un_error() {
        assert!(eval(SMALL, &["function f(a){"], &[], "''").is_err());
    }

    #[test]
    fn un_bucle_infinito_se_interrumpe_por_el_plazo() {
        let started = Instant::now();
        let out = eval(SMALL, &[], &[], "(function(){ while (true) {} })()");
        assert_eq!(out, Err("el script tardó demasiado".to_owned()));
        assert!(started.elapsed() < SMALL.time + Duration::from_secs(5));
    }

    #[test]
    fn pedir_demasiada_memoria_es_un_error() {
        let out = eval(
            SMALL,
            &[],
            &[],
            r#"(function(){ var s = "x"; while (true) { s = s + s } })()"#,
        );
        assert!(out.is_err());
    }

    #[test]
    fn el_motor_no_trae_funciones_de_red_ni_de_archivos() {
        let expression = r#"(function(){
            var names = ["fetch","XMLHttpRequest","require","process","std","os","import","WebSocket","Deno"];
            var found = [];
            for (var i = 0; i < names.length; i++) {
                if (typeof globalThis[names[i]] !== "undefined") found.push(names[i]);
            }
            return found.join(",");
        })()"#;
        assert_eq!(eval(SMALL, &[], &[], expression).as_deref(), Ok(""));
    }

    #[test]
    fn cada_llamada_usa_un_motor_nuevo_sin_estado_compartido() {
        let scripts = ["var n = 0; function f(){ n = n + 1; return String(n) }"];
        assert_eq!(eval(SMALL, &scripts, &[], "f()").as_deref(), Ok("1"));
        assert_eq!(eval(SMALL, &scripts, &[], "f()").as_deref(), Ok("1"));
    }
}
