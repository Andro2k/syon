//! Puerto del almacén de carátulas de la música. El adaptador baja la miniatura de una pista del CDN de YouTube, la
//! guarda en la caché y devuelve la ruta del archivo; la interfaz la dibuja desde disco, sin hacer red.
//!
//! Comparte errores y futuro con el almacén de emotes ([`ImageError`], [`ImageFuture`]): lo que cambia es la clave
//! (el identificador del vídeo, ya validado, y no un identificador que escriba alguien) y de dónde se acepta la imagen.

use crate::{image_store::ImageFuture, music::VideoId};

/// Dominios de los que YouTube sirve las miniaturas de las pistas y las fotos de los artistas.
const TRUSTED_DOMAINS: [&str; 3] = ["ytimg.com", "googleusercontent.com", "ggpht.com"];

/// Si `url` es `https` y su host es uno de los CDN de YouTube o un subdominio suyo. No hay que fiarse de la dirección que
/// trae una pista aunque salga del cliente de YouTube: es lo que impide que una respuesta rara mande al adaptador a una
/// dirección de la red local.
#[must_use]
pub fn is_trusted_cover_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..authority_end];
    let plain = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if !plain || url.chars().any(|c| c.is_whitespace() || c == '\\') {
        return false;
    }
    let host = host.to_ascii_lowercase();
    TRUSTED_DOMAINS.iter().any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// La dirección de la que se baja la carátula de `url`. La miniatura `hqdefault` de YouTube es de 4:3 con franjas negras
/// arriba y abajo cosidas a la imagen; `mqdefault` es de 16:9 sin franjas, y recortada al centro en un cuadrado deja la
/// portada entera en las pistas de artista («Topic») y el centro del fotograma en el resto. Cualquier otra dirección se
/// deja como está.
#[must_use]
pub fn cover_download_url(url: &str) -> String {
    match url.strip_suffix("/hqdefault.jpg") {
        Some(base) if base.contains("ytimg.com/vi/") => format!("{base}/mqdefault.jpg"),
        _ => url.to_owned(),
    }
}

/// Almacén de carátulas: la baja si no la tiene y devuelve la ruta del archivo.
pub trait CoverStore: Send + Sync {
    /// Devuelve la carátula de la pista `id`, bajándola de `url` a la caché si aún no está. Con una `url` que no sea de
    /// los CDN de YouTube no hace red y devuelve un error.
    fn fetch<'a>(&'a self, id: &'a VideoId, url: &'a str) -> ImageFuture<'a>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acepta_los_cdn_de_youtube_y_sus_subdominios() {
        assert!(is_trusted_cover_url("https://i.ytimg.com/vi/abc/hq.jpg"));
        assert!(is_trusted_cover_url("https://ytimg.com/a.jpg"));
        assert!(is_trusted_cover_url(
            "https://lh3.googleusercontent.com/x=w226-h226"
        ));
        assert!(is_trusted_cover_url("https://yt3.ggpht.com/a"));
        assert!(is_trusted_cover_url("https://I.YTIMG.COM/a.jpg"));
    }

    #[test]
    fn la_miniatura_sin_franjas_sustituye_a_hqdefault_solo_en_los_cdn_de_videos() {
        assert_eq!(
            cover_download_url("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg"
        );
        for same in [
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg",
            "https://lh3.googleusercontent.com/hqdefault.jpg",
            "https://yt3.ggpht.com/a=s88",
        ] {
            assert_eq!(cover_download_url(same), same);
        }
    }

    #[test]
    fn rechaza_lo_que_no_es_https_ni_de_esos_dominios() {
        assert!(!is_trusted_cover_url("http://i.ytimg.com/a.jpg"));
        assert!(!is_trusted_cover_url("https://evilytimg.com/a.jpg"));
        assert!(!is_trusted_cover_url("https://ytimg.com.evil.com/a.jpg"));
        assert!(!is_trusted_cover_url("https://i.ytimg.com@evil.com/a.jpg"));
        assert!(!is_trusted_cover_url("https://i.ytimg.com:444/a.jpg"));
        assert!(!is_trusted_cover_url("https://localhost/a.jpg"));
        assert!(!is_trusted_cover_url("https://192.168.0.1/a.jpg"));
        assert!(!is_trusted_cover_url("https://i.ytimg.com/a b.jpg"));
        assert!(!is_trusted_cover_url("data:image/png;base64,AAAA"));
        assert!(!is_trusted_cover_url(""));
    }
}
