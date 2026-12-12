//! Fuente de música de SYON: un cliente propio de YouTube que implementa el puerto
//! [`TrackSource`](syon_app::TrackSource) (diseño 011 y ADR-0029).
//!
//! Busca, consulta y lee el audio **entero en memoria**, sin `yt-dlp`, sin navegador y sin
//! escribir ningún archivo. Solo habla con los hosts de YouTube y de su servidor de medios
//! (`hosts.rs`), también en cada redirección y en cada dirección de audio que llega en una
//! respuesta. Los nombres y versiones con que se presenta están en `profiles.rs`, el único sitio
//! donde se actualizan cuando YouTube los cambia.

mod client;
mod hosts;
mod js;
mod parse;
mod player_script;
mod profiles;
mod solver;
#[cfg(test)]
mod test_support;

pub use client::YoutubeClient;

#[cfg(test)]
mod tests {
    /// El audio vive solo en memoria (diseño 011, sección 10): el código de producción del crate no
    /// debe tocar el sistema de archivos. La prueba lee los fuentes, sin su módulo de pruebas.
    #[test]
    fn el_codigo_de_produccion_no_escribe_archivos() {
        const SOURCES: [(&str, &str); 6] = [
            ("client.rs", include_str!("client.rs")),
            ("hosts.rs", include_str!("hosts.rs")),
            ("js.rs", include_str!("js.rs")),
            ("parse.rs", include_str!("parse.rs")),
            ("player_script.rs", include_str!("player_script.rs")),
            ("profiles.rs", include_str!("profiles.rs")),
        ];
        const FORBIDDEN: [&str; 6] = [
            "std::fs",
            "tokio::fs",
            "tempfile",
            "File::create",
            "OpenOptions",
            "write_all(",
        ];
        for (name, source) in SOURCES {
            let production = source
                .split("#[cfg(test)]\nmod tests")
                .next()
                .unwrap_or(source);
            for word in FORBIDDEN {
                assert!(!production.contains(word), "{name} usa `{word}`");
            }
        }
    }
}
