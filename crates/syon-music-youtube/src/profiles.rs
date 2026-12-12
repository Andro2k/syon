//! Perfiles de cliente de YouTube: los nombres, versiones y cabeceras con que el cliente se
//! presenta. **Son lo que YouTube cambia cada pocas semanas** y no se fijan en el diseño: este es
//! el único sitio donde se actualizan (diseño 011, sección 5). Los de audio (`VISIONOS`,
//! `IOS_PRODUCER` y `EMBEDDED`) llevan las versiones de julio de 2026 que usa Sonora, la referencia
//! de ideas del ADR-0037, y son de los que YouTube sirvió sin PO token. **Desde SYON no se han
//! contrastado con YouTube real** (P66): el registro dice qué cliente sirvió el audio.

use serde_json::{Value, json};

/// Dirección de la API interna de YouTube. El cliente solo pide a este host (`hosts.rs`).
pub(crate) const API_BASE: &str = "https://www.youtube.com/youtubei/v1";

/// Dirección del sitio de YouTube, de donde se baja el script del reproductor (D10). Es un host de
/// la lista de `hosts.rs`.
pub(crate) const SITE_BASE: &str = "https://www.youtube.com";

/// Página que nombra el reproductor vigente: de su ruta (`…/s/player/<id>/…`) sale el identificador.
pub(crate) const PLAYER_ID_PAGE: &str = "/iframe_api";

/// Página que reparte los identificadores de visitante: sin uno, YouTube trata cada petición de
/// audio como de un visitante anónimo desconocido y es más probable que pida confirmar que no es
/// un robot. Es un host de la lista de `hosts.rs`.
pub(crate) const VISITOR_PAGE: &str = "/sw.js_data";

/// Ruta del script del reproductor para un identificador de ocho caracteres hexadecimales, que
/// `player_id_from` ya validó. Es la variante de televisión: la función `n` de la de escritorio
/// dejó de resolverse fuera de un navegador (la que lee yt-dlp y la referencia de ideas). Cambia
/// cuando YouTube reorganiza sus rutas: se actualiza aquí.
pub(crate) fn player_script_path(player_id: &str) -> String {
    format!("/s/player/{player_id}/tv-player-ias.vflset/tv-player-ias.js")
}

/// Parte fija de la miniatura de una pista: `{THUMBNAIL_BASE}/{id}/hqdefault.jpg`. Es una
/// dirección conocida, no sale de la respuesta, y es el host que el servidor de overlays admite
/// para las imágenes (ADR-0026).
pub(crate) const THUMBNAIL_BASE: &str = "https://i.ytimg.com/vi";

/// Filtro «solo vídeos» de la búsqueda de YouTube.
pub(crate) const SEARCH_VIDEOS_ONLY: &str = "EgIQAQ==";

/// Cómo se presenta el cliente en una petición.
pub(crate) struct ClientProfile {
    /// `clientName` del contexto.
    pub(crate) name: &'static str,
    /// `clientVersion` del contexto.
    pub(crate) version: &'static str,
    /// Número del cliente para la cabecera `X-YouTube-Client-Name`.
    pub(crate) header_id: &'static str,
    /// `User-Agent` de la petición.
    pub(crate) user_agent: &'static str,
    /// Campos extra del contexto del cliente (dispositivo y sistema, si los pide).
    extra: &'static [(&'static str, &'static str)],
    /// Página que embebe el reproductor, para los clientes embebidos (`thirdParty.embedUrl`).
    embed_url: Option<&'static str>,
    /// Verdadero para los clientes que devuelven la firma cifrada y un parámetro `n` por
    /// reescribir, y por eso piden el `signatureTimestamp` del script del reproductor y lo
    /// resuelven con el solver (D10 y ADR-0046).
    ciphered: bool,
}

impl ClientProfile {
    /// Verdadero si las direcciones de este cliente necesitan el script del reproductor.
    pub(crate) const fn needs_script(&self) -> bool {
        self.ciphered
    }

    /// El objeto `context` de la petición, con idioma español y región de EE. UU. y, si hay, el
    /// identificador de visitante con que YouTube conoce a este cliente.
    pub(crate) fn context(&self, visitor: Option<&str>) -> Value {
        let mut client = json!({
            "clientName": self.name,
            "clientVersion": self.version,
            "userAgent": self.user_agent,
            "utcOffsetMinutes": 0,
            "hl": "es",
            "gl": "US",
        });
        if let Some(object) = client.as_object_mut() {
            for (key, value) in self.extra {
                object.insert((*key).to_owned(), json!(value));
            }
            if let Some(visitor) = visitor {
                object.insert("visitorData".to_owned(), json!(visitor));
            }
        }
        let mut context = json!({
            "client": client,
            "user": { "enableSafetyMode": false, "lockedSafetyMode": false },
            "request": { "useSsl": true, "internalExperimentFlags": [] },
        });
        if let Some(embed_url) = self.embed_url {
            context["thirdParty"] = json!({ "embedUrl": embed_url });
        }
        context
    }
}

/// Cliente de la web de YouTube, para la búsqueda.
pub(crate) const SEARCH_CLIENT: ClientProfile = ClientProfile {
    name: "WEB",
    version: "2.20250101.00.00",
    header_id: "1",
    user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36",
    extra: &[],
    embed_url: None,
    ciphered: false,
};

/// Cliente de la aplicación de visionOS: da direcciones directas de audio y no pide PO token. Es el
/// primero que se prueba.
pub(crate) const VISIONOS: ClientProfile = ClientProfile {
    name: "VISIONOS",
    version: "1.02",
    header_id: "101",
    user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
    extra: &[
        ("deviceMake", "Apple"),
        ("deviceModel", "RealityDevice17,1"),
        ("osName", "visionOS"),
        ("osVersion", "26.5.23O471"),
    ],
    embed_url: None,
    ciphered: false,
};

/// Cliente de la aplicación YouTube Studio de iPhone: direcciones directas y sin PO token, también
/// para un vídeo hecho para niños, que el de visionOS rechaza.
pub(crate) const IOS_PRODUCER: ClientProfile = ClientProfile {
    name: "IOS_PRODUCER",
    version: "0.147.945",
    header_id: "92",
    user_agent: "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    extra: &[
        ("deviceMake", "Apple"),
        ("deviceModel", "iPhone16,2"),
        ("osName", "iPhone"),
        ("osVersion", "18.3.2.22D82"),
    ],
    embed_url: None,
    ciphered: false,
};

/// Cliente de la aplicación de televisión en un Samsung con Tizen. Devuelve la firma cifrada y
/// no pide PO token, así que necesita el script del reproductor.
pub(crate) const TV_SAMSUNG: ClientProfile = ClientProfile {
    name: "TVHTML5",
    version: "5.20260707",
    header_id: "7",
    user_agent: "Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1",
    extra: &[
        ("deviceMake", "Samsung"),
        ("deviceModel", "UKS9800"),
        ("osName", "Tizen"),
        ("osVersion", "2.4.0"),
    ],
    embed_url: None,
    ciphered: true,
};

/// Reproductor incrustado en una página de terceros. Devuelve las direcciones con la firma cifrada
/// y sin PO token (D10), así que, como TV Samsung, necesita el script del reproductor. Se presenta embebido en una
/// página que no es de YouTube, como el cliente de referencia.
pub(crate) const EMBEDDED: ClientProfile = ClientProfile {
    name: "WEB_EMBEDDED_PLAYER",
    version: "2.20260708.00.00",
    header_id: "56",
    user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15,gzip(gfe)",
    extra: &[],
    embed_url: Some("https://www.reddit.com/"),
    ciphered: true,
};

/// Los clientes con que se pide el audio, en orden: si uno responde que no se puede reproducir (la
/// respuesta cambia de un cliente a otro) se prueba el siguiente. Primero los de direcciones
/// directas y al final los que las dan cifradas, que cuestan el script del reproductor. Qué cliente sirve lo cambia YouTube sin aviso, así
/// que esta lista es lo primero que se retoca.
pub(crate) const PLAYER_CLIENTS: [&ClientProfile; 4] =
    [&VISIONOS, &IOS_PRODUCER, &TV_SAMSUNG, &EMBEDDED];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_contexto_lleva_nombre_version_idioma_y_los_campos_extra() {
        let context = VISIONOS.context(None);
        assert_eq!(context["client"]["clientName"], "VISIONOS");
        assert_eq!(context["client"]["clientVersion"], VISIONOS.version);
        assert_eq!(context["client"]["hl"], "es");
        assert_eq!(context["client"]["osName"], "visionOS");
        assert_eq!(context["client"]["userAgent"], VISIONOS.user_agent);
        assert_eq!(context["client"]["utcOffsetMinutes"], 0);
        assert_eq!(SEARCH_CLIENT.context(None)["client"]["clientName"], "WEB");
        assert!(VISIONOS.context(None).get("thirdParty").is_none());
        assert!(EMBEDDED.needs_script() && TV_SAMSUNG.needs_script());
        assert!(!VISIONOS.needs_script() && !IOS_PRODUCER.needs_script());
        assert!(TV_SAMSUNG.context(None).get("thirdParty").is_none());
        assert_eq!(TV_SAMSUNG.context(None)["client"]["deviceModel"], "UKS9800");
        assert_eq!(
            EMBEDDED.context(None)["thirdParty"]["embedUrl"],
            "https://www.reddit.com/"
        );
    }

    #[test]
    fn el_script_del_reproductor_es_el_de_la_variante_de_television() {
        assert_eq!(
            player_script_path("ab12cd34"),
            "/s/player/ab12cd34/tv-player-ias.vflset/tv-player-ias.js"
        );
    }

    #[test]
    fn el_visitante_va_en_el_cliente_y_sin_el_no_hay_campo() {
        let with = VISIONOS.context(Some("CgtVisitante123456789012"));
        assert_eq!(with["client"]["visitorData"], "CgtVisitante123456789012");
        assert!(
            VISIONOS.context(None)["client"]
                .get("visitorData")
                .is_none()
        );
        assert_eq!(with["user"]["lockedSafetyMode"], false);
        assert_eq!(with["request"]["useSsl"], true);
    }

    #[test]
    fn los_clientes_de_audio_se_prueban_en_orden_y_se_distinguen() {
        let names: Vec<&str> = PLAYER_CLIENTS.iter().map(|client| client.name).collect();
        assert_eq!(
            names,
            ["VISIONOS", "IOS_PRODUCER", "TVHTML5", "WEB_EMBEDDED_PLAYER"]
        );
        let mut ids: Vec<&str> = PLAYER_CLIENTS
            .iter()
            .map(|client| client.header_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4, "cada cliente tiene su propio número");
        for client in PLAYER_CLIENTS {
            assert!(!client.version.is_empty() && !client.user_agent.is_empty());
            assert_eq!(client.context(None)["client"]["clientName"], client.name);
        }
    }
}
