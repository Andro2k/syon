use crate::{
    hosts::HostPolicy,
    parse::{AudioStream, PlayerInfo, issued_visitor, parse_player, parse_search, parse_visitor},
    player_script::{PlayerScript, ScriptStore, player_id_from},
    profiles::{
        API_BASE, ClientProfile, PLAYER_CLIENTS, PLAYER_ID_PAGE, SEARCH_CLIENT, SEARCH_VIDEOS_ONLY,
        SITE_BASE, VISIONOS, VISITOR_PAGE, player_script_path,
    },
    solver::Solver,
};
use reqwest::{Client, Response, StatusCode, Url, redirect};
use serde_json::{Value, json};
use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    sync::{Arc, Mutex},
    time::Duration,
};
use syon_app::{Track, TrackAudio, TrackSource, TrackSourceError, TrackSourceFuture, VideoId};

/// Plazo de cada petición, también de cada rango de audio.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Plazo para abrir la conexión.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Redirecciones que se siguen como máximo.
const MAX_REDIRECTS: usize = 5;
/// Bytes que se piden por rango de audio. El servidor de medios sirve a buena velocidad un rango
/// acotado y corta o ralentiza una descarga larga; un mebibyte por petición es lo que usa Sonora.
const CHUNK_BYTES: u64 = 1024 * 1024;
/// Intentos por rango ante un fallo de red o un error del servidor.
const ATTEMPTS: u32 = 3;
/// Espera entre dos intentos de un mismo rango.
const RETRY_DELAY: Duration = Duration::from_millis(500);
/// Tope de bytes de una respuesta de la API (JSON), que no es audio.
const MAX_API_BYTES: u64 = 4 * 1024 * 1024;
/// Tope de bytes de la página que nombra el reproductor vigente.
const MAX_PAGE_BYTES: u64 = 1024 * 1024;
/// Tope de bytes del script del reproductor (pesa unos pocos MB).
const MAX_SCRIPT_BYTES: u64 = 12 * 1024 * 1024;

/// Ajustes que las pruebas sustituyen: los de la descarga, que acortan, y el solver del script del
/// reproductor, que cambian por uno que no cuesta segundos.
#[derive(Debug, Clone, Copy)]
struct Tuning {
    chunk_bytes: u64,
    attempts: u32,
    retry_delay: Duration,
    solver: Solver,
}

impl Tuning {
    const DEFAULT: Self = Self {
        chunk_bytes: CHUNK_BYTES,
        attempts: ATTEMPTS,
        retry_delay: RETRY_DELAY,
        solver: Solver::EJS,
    };
}

/// Cliente de invitado de YouTube. Es barato de clonar y no guarda ninguna sesión.
#[derive(Clone)]
pub struct YoutubeClient {
    http: Client,
    api_base: String,
    /// Dirección del sitio, de donde salen la página del reproductor y su script.
    site_base: String,
    policy: HostPolicy,
    tuning: Tuning,
    /// El script del reproductor ya leído, compartido entre los clones del cliente.
    scripts: Arc<ScriptStore>,
    /// El identificador de visitante con que YouTube conoce a este cliente, compartido entre los
    /// clones. Vacío hasta la primera petición de audio.
    visitor: Arc<Mutex<Option<String>>>,
}

impl YoutubeClient {
    /// Crea el cliente con la política de hosts de producción.
    pub fn new() -> Result<Self, TrackSourceError> {
        Self::build(
            API_BASE.to_owned(),
            SITE_BASE.to_owned(),
            HostPolicy::youtube(),
            Tuning::DEFAULT,
        )
    }

    #[cfg(test)]
    fn for_tests(base_url: &str, port: u16, tuning: Tuning) -> Self {
        Self::build(
            format!("{base_url}/youtubei/v1"),
            base_url.to_owned(),
            HostPolicy::with_test_server(port),
            tuning,
        )
        .unwrap()
    }

    fn build(
        api_base: String,
        site_base: String,
        policy: HostPolicy,
        tuning: Tuning,
    ) -> Result<Self, TrackSourceError> {
        let redirects = redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("demasiadas redirecciones")
            } else if policy.allows(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("redirección a un host no permitido")
            }
        });
        let http = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(redirects)
            .build()
            .map_err(|error| TrackSourceError::Network(short(&error)))?;
        Ok(Self {
            http,
            api_base,
            site_base,
            policy,
            tuning,
            scripts: Arc::new(ScriptStore::default()),
            visitor: Arc::new(Mutex::new(None)),
        })
    }

    /// Una dirección que se puede pedir: bien formada y de un host de la lista.
    fn checked_url(&self, text: &str) -> Result<Url, TrackSourceError> {
        let url = Url::parse(text)
            .map_err(|_| TrackSourceError::Unreadable("dirección mal formada".into()))?;
        if self.policy.allows(&url) {
            Ok(url)
        } else {
            Err(TrackSourceError::Unavailable(
                "la dirección es de un host que no se admite".into(),
            ))
        }
    }

    /// Pide un método de la API interna con el perfil de cliente dado y devuelve su JSON. Con un
    /// `visitor`, el cliente se presenta con él en el contexto y en `X-Goog-Visitor-Id`.
    async fn post_api(
        &self,
        method: &str,
        profile: &ClientProfile,
        mut body: Value,
        visitor: Option<&str>,
    ) -> Result<Value, ApiError> {
        body["context"] = profile.context(visitor);
        let url = self.checked_url(&format!("{}/{method}?prettyPrint=false", self.api_base))?;
        let mut request = self
            .http
            .post(url)
            .header("User-Agent", profile.user_agent)
            .header("X-YouTube-Client-Name", profile.header_id)
            .header("X-YouTube-Client-Version", profile.version);
        if let Some(visitor) = visitor {
            request = request.header("X-Goog-Visitor-Id", visitor);
        }
        let response = request
            .json(&body)
            .send()
            .await
            .map_err(|error| TrackSourceError::Network(short(&error)))?;
        if !response.status().is_success() {
            return Err(ApiError::Status(response.status().as_u16()));
        }
        let bytes = read_limited(response, MAX_API_BYTES).await?;
        Ok(serde_json::from_slice(&bytes)
            .map_err(|_| TrackSourceError::Unreadable("la respuesta no es JSON".into()))?)
    }

    /// Pide el reproductor de un vídeo con cada cliente de [`PLAYER_CLIENTS`], por orden, hasta que
    /// uno dé una pista con audio. Solo se prueba otro cliente si el anterior dijo que no se puede
    /// reproducir o respondió algo ilegible: un vídeo que no existe, uno demasiado grande o un
    /// fallo de red no cambian con el cliente. Si ninguno sirve, el error es el del primero, que es
    /// el más representativo, y los de todos quedan en el registro.
    async fn player(&self, id: &VideoId) -> Result<Resolved, TrackSourceError> {
        self.player_from(id, 0).await
    }

    /// Como [`Self::player`], pero empezando por el cliente número `start` de la lista.
    async fn player_from(&self, id: &VideoId, start: usize) -> Result<Resolved, TrackSourceError> {
        let mut first_error = None;
        for (index, profile) in PLAYER_CLIENTS.iter().enumerate().skip(start) {
            match self.player_with(id, profile).await {
                Ok(info) => {
                    log::info!(
                        "música: el cliente {} dio el audio de {}",
                        profile.name,
                        id.as_str()
                    );
                    return Ok(Resolved {
                        info,
                        user_agent: profile.user_agent,
                        client: index,
                    });
                }
                Err(
                    error @ (TrackSourceError::NotFound
                    | TrackSourceError::TooLarge { .. }
                    | TrackSourceError::Network(_)),
                ) => {
                    log::warn!(
                        "música: el cliente {} falló y no se prueba otro: {error}",
                        profile.name
                    );
                    return Err(error);
                }
                Err(error) => {
                    log::warn!(
                        "música: el cliente {} no sirvió el audio: {error}",
                        profile.name
                    );
                    first_error.get_or_insert(error);
                }
            }
        }
        Err(first_error.unwrap_or(TrackSourceError::NotFound))
    }

    async fn player_with(
        &self,
        id: &VideoId,
        profile: &ClientProfile,
    ) -> Result<PlayerInfo, TrackSourceError> {
        let mut body = json!({
            "videoId": id.as_str(),
            "contentCheckOk": true,
            "racyCheckOk": true,
            "cpn": nonce(),
            "playbackContext": {
                "contentPlaybackContext": { "vis": 0, "splay": false, "lactMilliseconds": "-1" }
            },
        });
        // Un cliente embebido devuelve la firma cifrada: hace falta el script del reproductor,
        // tanto para pedir con su `signatureTimestamp` como para descifrarla (D10).
        let script = if profile.needs_script() {
            let script = self.script().await?;
            if let Some(timestamp) = script.signature_timestamp() {
                body["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"] =
                    json!(timestamp);
            }
            Some(script)
        } else {
            None
        };
        let visitor = self.visitor().await;
        let mut response = self
            .post_api("player", profile, body.clone(), visitor.as_deref())
            .await
            .map_err(player_failure)?;
        // Si YouTube rechazó al visitante, la respuesta trae el que sí admite: se adopta y la
        // petición se repite una sola vez. Uno igual al ya usado no cambiaría nada.
        if let Some(issued) =
            issued_visitor(&response).filter(|issued| visitor.as_deref() != Some(issued.as_str()))
        {
            log::debug!(
                "música: el cliente {} rechazó al visitante; se repite con el que YouTube emitió",
                profile.name
            );
            self.adopt_visitor(issued.clone());
            response = self
                .post_api("player", profile, body, Some(&issued))
                .await
                .map_err(player_failure)?;
        }
        let mut info = parse_player(id, &response, script.is_some())?;
        if let Some(script) = script {
            info.stream = Self::resolve_stream(info.stream, &script).await?;
        }
        Ok(info)
    }

    /// Descifra la firma y reescribe el parámetro `n` de una dirección de un cliente que necesita
    /// el script del reproductor, con el solver, en una sola pasada. Si no se puede reescribir `n`,
    /// la dirección se queda como está: YouTube la ralentizará o la rechazará, y entonces el
    /// cliente pasa al siguiente.
    async fn resolve_stream(
        mut stream: AudioStream,
        script: &PlayerScript,
    ) -> Result<AudioStream, TrackSourceError> {
        let n = query_param(&stream.url, "n");
        let cipher = stream.cipher.take();
        let solved = script
            .solve(
                cipher.as_ref().map(|cipher| cipher.signature.as_str()),
                n.as_deref(),
            )
            .await?;
        if let (Some(cipher), Some(signature)) = (cipher, solved.signature) {
            stream.url = with_query_param(&stream.url, &cipher.param, &signature)?;
        }
        if let Some(n) = solved.n {
            stream.url = with_query_param(&stream.url, "n", &n)?;
        }
        Ok(stream)
    }

    /// El identificador de visitante: el que se recuerda o, si no hay, uno que se pide a YouTube.
    /// Si no se consigue, el cliente se presenta sin él y se vuelve a intentar en la próxima
    /// petición: un fallo aquí nunca impide pedir el audio.
    async fn visitor(&self) -> Option<String> {
        if let Some(known) = self.visitor.lock().ok().and_then(|slot| slot.clone()) {
            return Some(known);
        }
        let url = format!("{}{VISITOR_PAGE}", self.site_base);
        match self
            .get_text(&url, MAX_PAGE_BYTES, VISIONOS.user_agent)
            .await
        {
            Ok(page) => {
                let visitor = parse_visitor(&page);
                match &visitor {
                    Some(visitor) => self.adopt_visitor(visitor.clone()),
                    None => log::warn!("música: YouTube no dio un identificador de visitante"),
                }
                visitor
            }
            Err(error) => {
                log::warn!("música: no se pudo pedir un visitante a YouTube: {error}");
                None
            }
        }
    }

    /// Recuerda el identificador de visitante con que se piden las pistas desde ahora.
    fn adopt_visitor(&self, visitor: String) {
        if let Ok(mut slot) = self.visitor.lock() {
            *slot = Some(visitor);
        }
    }

    /// El script del reproductor vigente: el que se recuerda o, si no hay, el que se baja y se
    /// lee. Un fallo es siempre «no disponible» para que se pruebe el cliente siguiente.
    async fn script(&self) -> Result<Arc<PlayerScript>, TrackSourceError> {
        let unavailable = |error: TrackSourceError| {
            TrackSourceError::Unavailable(format!(
                "no se pudo obtener el script del reproductor: {error}"
            ))
        };
        let player_id = match self.scripts.fresh_player_id() {
            Some(player_id) => player_id,
            None => {
                let page = self
                    .get_text(
                        &format!("{}{PLAYER_ID_PAGE}", self.site_base),
                        MAX_PAGE_BYTES,
                        SEARCH_CLIENT.user_agent,
                    )
                    .await
                    .map_err(unavailable)?;
                let player_id = player_id_from(&page).ok_or_else(|| {
                    TrackSourceError::Unavailable(
                        "YouTube no dijo cuál es su reproductor actual".into(),
                    )
                })?;
                self.scripts.set_player_id(player_id.clone());
                player_id
            }
        };
        if let Some(script) = self.scripts.script_of(&player_id) {
            return Ok(script);
        }
        let source = self
            .get_text(
                &format!("{}{}", self.site_base, player_script_path(&player_id)),
                MAX_SCRIPT_BYTES,
                SEARCH_CLIENT.user_agent,
            )
            .await
            .map_err(unavailable)?;
        let started = std::time::Instant::now();
        let script = PlayerScript::load(self.tuning.solver, source).await;
        match script.failure() {
            None => log::info!(
                "música: script del reproductor {player_id} preparado en {:.1} s",
                started.elapsed().as_secs_f32()
            ),
            Some(reason) => log::warn!(
                "música: no se pudo preparar el script del reproductor {player_id}: {reason}"
            ),
        }
        if script.signature_timestamp().is_none() {
            log::warn!("música: el script del reproductor {player_id} no trae signatureTimestamp");
        }
        let script = Arc::new(script);
        self.scripts.set_script(player_id, Arc::clone(&script));
        Ok(script)
    }

    /// Pide una página o un script de YouTube y devuelve su texto, sin pasar de `limit` bytes.
    async fn get_text(
        &self,
        url: &str,
        limit: u64,
        user_agent: &str,
    ) -> Result<String, TrackSourceError> {
        let url = self.checked_url(url)?;
        let response = self
            .http
            .get(url)
            .header("User-Agent", user_agent)
            .send()
            .await
            .map_err(|error| TrackSourceError::Network(short(&error)))?;
        if !response.status().is_success() {
            return Err(TrackSourceError::Network(format!(
                "YouTube respondió {}",
                response.status().as_u16()
            )));
        }
        let bytes = read_limited(response, limit).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Lee el audio entero por rangos. Si la dirección caduca (YouTube responde 403, 404 o 410)
    /// la pide de nuevo una vez y sigue desde donde iba.
    async fn download(
        &self,
        id: &VideoId,
        mut stream: AudioStream,
        resolved_by: (&'static str, usize),
        max_bytes: u64,
    ) -> Result<Vec<u8>, TrackSourceError> {
        let (mut user_agent, mut client) = resolved_by;
        let mut buffer: Vec<u8> = Vec::new();
        let mut total = stream.content_length;
        let mut renewed = false;
        loop {
            let offset = buffer.len() as u64;
            if total.is_some_and(|total| offset >= total) {
                break;
            }
            let mut end = offset + self.tuning.chunk_bytes - 1;
            if let Some(total) = total {
                end = end.min(total - 1);
            }
            let url = self.checked_url(&stream.url)?;
            match self
                .fetch_range(
                    &url,
                    user_agent,
                    offset,
                    end,
                    max_bytes - offset.min(max_bytes),
                )
                .await
            {
                Ok(chunk) => {
                    if chunk.bytes.is_empty() {
                        return Err(TrackSourceError::Unreadable(
                            "el servidor de audio devolvió un rango vacío".into(),
                        ));
                    }
                    if chunk.whole_body && offset > 0 {
                        return Err(TrackSourceError::Unreadable(
                            "el servidor de audio ignoró el rango pedido".into(),
                        ));
                    }
                    let requested = end - offset + 1;
                    let short_chunk = (chunk.bytes.len() as u64) < requested;
                    if chunk.whole_body {
                        buffer.clear();
                    }
                    buffer.extend_from_slice(&chunk.bytes);
                    if buffer.len() as u64 > max_bytes {
                        return Err(TrackSourceError::TooLarge { max_bytes });
                    }
                    if chunk.whole_body {
                        break;
                    }
                    total = chunk.total.or(total);
                    if total.is_none() && short_chunk {
                        break;
                    }
                }
                Err(ChunkError::Expired(status)) => {
                    log::warn!(
                        "música: el servidor de audio rechazó al cliente {} con {}",
                        PLAYER_CLIENTS[client].name,
                        status.as_u16()
                    );
                    let rejected = || {
                        TrackSourceError::Unavailable(format!(
                            "YouTube rechazó la descarga del audio ({})",
                            status.as_u16()
                        ))
                    };
                    // Un rechazo antes del primer byte no es una dirección caducada: ese cliente
                    // no sirve y se pasa al siguiente. A mitad de descarga sí puede ser caducidad:
                    // se renueva con el mismo cliente, una sola vez.
                    let start = if buffer.is_empty() {
                        client + 1
                    } else if renewed {
                        return Err(rejected());
                    } else {
                        renewed = true;
                        client
                    };
                    let Ok(resolved) = self.player_from(id, start).await else {
                        return Err(rejected());
                    };
                    if resolved.client != client {
                        buffer.clear();
                    }
                    total = resolved.info.stream.content_length;
                    stream = resolved.info.stream;
                    user_agent = resolved.user_agent;
                    client = resolved.client;
                }
                // El límite que se midió en el rango es lo que queda, no el máximo total.
                Err(ChunkError::Failed(TrackSourceError::TooLarge { .. })) => {
                    return Err(TrackSourceError::TooLarge { max_bytes });
                }
                // `fetch_range` ya agotó los reintentos: un `Retry` que llega aquí es un fallo.
                Err(ChunkError::Failed(error) | ChunkError::Retry(error)) => return Err(error),
            }
        }
        if buffer.is_empty() {
            return Err(TrackSourceError::Unreadable("el audio llegó vacío".into()));
        }
        if let Some(total) = total
            && buffer.len() as u64 != total
        {
            return Err(TrackSourceError::Unreadable(
                "el audio llegó incompleto".into(),
            ));
        }
        Ok(buffer)
    }

    /// Pide un rango, con reintentos ante un fallo de red o un error del servidor.
    async fn fetch_range(
        &self,
        url: &Url,
        user_agent: &str,
        start: u64,
        end: u64,
        room: u64,
    ) -> Result<Chunk, ChunkError> {
        let mut last = ChunkError::Failed(TrackSourceError::Network("sin intentos".into()));
        for attempt in 0..self.tuning.attempts {
            if attempt > 0 {
                tokio::time::sleep(self.tuning.retry_delay).await;
            }
            match self.try_range(url, user_agent, start, end, room).await {
                Ok(chunk) => return Ok(chunk),
                Err(ChunkError::Retry(error)) => last = ChunkError::Failed(error),
                Err(other) => return Err(other),
            }
        }
        Err(last)
    }

    async fn try_range(
        &self,
        url: &Url,
        user_agent: &str,
        start: u64,
        end: u64,
        room: u64,
    ) -> Result<Chunk, ChunkError> {
        let response = self
            .http
            .get(url.clone())
            .header("Range", format!("bytes={start}-{end}"))
            .header("User-Agent", user_agent)
            .header("Origin", SITE_BASE)
            .header("Referer", format!("{SITE_BASE}/"))
            .header("Accept-Encoding", "identity")
            .send()
            .await
            .map_err(|error| ChunkError::Retry(TrackSourceError::Network(short(&error))))?;
        let status = response.status();
        match status {
            StatusCode::PARTIAL_CONTENT | StatusCode::OK => {}
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE => {
                return Err(ChunkError::Expired(status));
            }
            other if other.is_server_error() || other == StatusCode::TOO_MANY_REQUESTS => {
                return Err(ChunkError::Retry(TrackSourceError::Network(format!(
                    "el servidor de audio respondió {}",
                    other.as_u16()
                ))));
            }
            other => {
                return Err(ChunkError::Failed(TrackSourceError::Network(format!(
                    "el servidor de audio respondió {}",
                    other.as_u16()
                ))));
            }
        }
        let total = response
            .headers()
            .get("content-range")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range_total);
        let whole_body = status == StatusCode::OK;
        if whole_body
            && response
                .content_length()
                .is_some_and(|length| length > room)
        {
            return Err(ChunkError::Failed(TrackSourceError::TooLarge {
                max_bytes: room,
            }));
        }
        let bytes = read_limited(response, room)
            .await
            .map_err(|error| match error {
                TrackSourceError::Network(_) => ChunkError::Retry(error),
                other => ChunkError::Failed(other),
            })?;
        Ok(Chunk {
            bytes,
            total,
            whole_body,
        })
    }
}

/// La respuesta del reproductor y el cliente que la dio: las direcciones de audio se piden con el
/// mismo `User-Agent` con que se pidieron.
struct Resolved {
    info: PlayerInfo,
    user_agent: &'static str,
    /// Posición del cliente que la dio en [`PLAYER_CLIENTS`].
    client: usize,
}

/// Un rango leído.
struct Chunk {
    bytes: Vec<u8>,
    /// Tamaño total del audio, si el servidor lo dijo en `Content-Range`.
    total: Option<u64>,
    /// El servidor ignoró el rango y mandó el audio entero (`200`).
    whole_body: bool,
}

enum ChunkError {
    /// El servidor de audio rechazó la dirección (403, 404 o 410).
    Expired(StatusCode),
    /// Vale la pena reintentar.
    Retry(TrackSourceError),
    /// No se puede seguir.
    Failed(TrackSourceError),
}

/// Por qué falló una petición a la API: el estado HTTP que respondió, que el reproductor necesita
/// para decidir si prueba otro cliente, u otra causa.
enum ApiError {
    Status(u16),
    Other(TrackSourceError),
}

impl From<TrackSourceError> for ApiError {
    fn from(error: TrackSourceError) -> Self {
        Self::Other(error)
    }
}

impl From<ApiError> for TrackSourceError {
    fn from(error: ApiError) -> Self {
        match error {
            ApiError::Status(code) => Self::Network(format!("YouTube respondió {code}")),
            ApiError::Other(error) => error,
        }
    }
}

/// El error de una petición `player`. Un 4xx (salvo el 429, que limita por cuenta y no por cliente)
/// lo da ese cliente a ese vídeo, y otro cliente puede servirlo: no cuenta como fallo de red y deja
/// paso al siguiente. Un 5xx, el 429 y los fallos de transporte siguen cortando la búsqueda.
fn player_failure(error: ApiError) -> TrackSourceError {
    match error {
        ApiError::Status(code) if (400..500).contains(&code) && code != 429 => {
            TrackSourceError::Unavailable(format!("YouTube respondió {code} a este cliente"))
        }
        other => other.into(),
    }
}

/// El `cpn` de una petición de reproductor: 16 caracteres al azar del alfabeto de YouTube, como el
/// que genera un cliente real para cada reproducción. No es un secreto: solo ha de variar.
fn nonce() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(16);
    for round in 0..2u8 {
        // `RandomState` se siembra al azar en cada proceso y en cada instancia.
        let bits = RandomState::new().hash_one(round);
        for index in 0..8 {
            let position = usize::try_from((bits >> (index * 6)) & 63).unwrap_or(0);
            out.push(char::from(ALPHABET[position]));
        }
    }
    out
}

/// El valor, ya decodificado, del parámetro `key` de la consulta de una dirección.
fn query_param(url: &str, key: &str) -> Option<String> {
    Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

/// La dirección con `key=value` en su consulta: reemplaza el parámetro si está y lo añade al
/// final si no. Toca solo ese parámetro: el resto de la consulta (que YouTube firma) se deja como
/// llegó, sin recodificarlo.
fn with_query_param(url: &str, key: &str, value: &str) -> Result<String, TrackSourceError> {
    let (base, fragment) = match url.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (url, None),
    };
    let (path, query) = base.split_once('?').unwrap_or((base, ""));
    let encoded = percent_encode(value);
    let mut replaced = false;
    let mut parts: Vec<String> = query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.split('=').next() == Some(key) {
                replaced = true;
                format!("{key}={encoded}")
            } else {
                part.to_owned()
            }
        })
        .collect();
    if !replaced {
        parts.push(format!("{key}={encoded}"));
    }
    let mut out = format!("{path}?{}", parts.join("&"));
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    Url::parse(&out)
        .map_err(|_| TrackSourceError::Unreadable("dirección de audio mal formada".into()))?;
    Ok(out)
}

/// Codifica un valor de consulta: solo pasan sin cambios las letras, las cifras y `-_.~`.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// El tamaño total de un `Content-Range: bytes 0-99/1000`; `None` si no lo dice (`*`).
fn parse_content_range_total(value: &str) -> Option<u64> {
    value.rsplit('/').next()?.trim().parse().ok()
}

/// Lee el cuerpo sin pasar de `limit` bytes. Si lo pasa, falla sin seguir leyendo.
async fn read_limited(mut response: Response, limit: u64) -> Result<Vec<u8>, TrackSourceError> {
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| TrackSourceError::Network(short(&error)))?
    {
        if (out.len() + chunk.len()) as u64 > limit {
            return Err(TrackSourceError::TooLarge { max_bytes: limit });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Resumen de un error de red sin la dirección, que puede llevar datos de la pista.
fn short(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "tiempo de espera agotado".into()
    } else if error.is_connect() {
        "no se pudo conectar".into()
    } else if error.is_redirect() {
        "redirección no permitida".into()
    } else {
        "error de red".into()
    }
}

impl TrackSource for YoutubeClient {
    fn search<'a>(&'a self, query: &'a str) -> TrackSourceFuture<'a, Track> {
        Box::pin(async move {
            let body = json!({ "query": query, "params": SEARCH_VIDEOS_ONLY });
            let response = self.post_api("search", &SEARCH_CLIENT, body, None).await?;
            parse_search(&response).ok_or(TrackSourceError::NotFound)
        })
    }

    fn lookup<'a>(&'a self, id: &'a VideoId) -> TrackSourceFuture<'a, Track> {
        Box::pin(async move { Ok(self.player(id).await?.info.track) })
    }

    fn open<'a>(&'a self, track: &'a Track, max_bytes: u64) -> TrackSourceFuture<'a, TrackAudio> {
        Box::pin(async move {
            let resolved = self.player(&track.id).await?;
            if resolved
                .info
                .stream
                .content_length
                .is_some_and(|length| length > max_bytes)
            {
                return Err(TrackSourceError::TooLarge { max_bytes });
            }
            let bytes = self
                .download(
                    &track.id,
                    resolved.info.stream,
                    (resolved.user_agent, resolved.client),
                    max_bytes,
                )
                .await?;
            Ok(TrackAudio::new(bytes))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{IOS_PRODUCER, VISIONOS};
    use crate::test_support::{FakeServer, Reply, Request, serve, serve_player_pages};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const ID: &str = "dQw4w9WgXcQ";

    fn id() -> VideoId {
        VideoId::parse(ID).unwrap()
    }

    fn track() -> Track {
        Track {
            id: id(),
            title: "Título".into(),
            artist: "Autor".into(),
            duration: Duration::from_secs(212),
            thumbnail: None,
        }
    }

    /// Audio de prueba de 23 bytes: con rangos de 10 salen tres.
    fn audio() -> Vec<u8> {
        (0..23u8).collect()
    }

    fn client(server: &FakeServer, chunk_bytes: u64) -> YoutubeClient {
        YoutubeClient::for_tests(
            &server.url(),
            server.addr.port(),
            Tuning {
                chunk_bytes,
                attempts: 3,
                retry_delay: Duration::ZERO,
                solver: Solver::STUB,
            },
        )
    }

    fn player_json(media_url: &str, length: Option<usize>) -> Value {
        let mut format = json!({
            "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "url": media_url, "bitrate": 128_000
        });
        if let Some(length) = length {
            format["contentLength"] = json!(length.to_string());
        }
        json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "videoId": ID, "title": "Título", "author": "Autor", "lengthSeconds": "212" },
            "streamingData": { "adaptiveFormats": [format] }
        })
    }

    /// Responde un rango del audio como un servidor de medios: `206` con `Content-Range`.
    fn ranged(data: &[u8], request: &Request, with_total: bool) -> Reply {
        let range = request.headers.get("range").cloned().unwrap_or_default();
        let (start, end) = range
            .strip_prefix("bytes=")
            .and_then(|text| text.split_once('-'))
            .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
            .unwrap_or((0, data.len() - 1));
        let end = end.min(data.len() - 1);
        let body = if start < data.len() {
            data[start..=end].to_vec()
        } else {
            Vec::new()
        };
        let mut headers = Vec::new();
        if with_total {
            headers.push((
                "Content-Range".to_owned(),
                format!("bytes {start}-{end}/{}", data.len()),
            ));
        }
        Reply {
            status: 206,
            headers,
            body,
        }
    }

    /// Servidor con la API en `/youtubei/v1/...` y el audio en `/media...`.
    async fn media_server(length: Option<usize>) -> FakeServer {
        serve(move |addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, length))
                } else if request.path.starts_with("/media") {
                    ranged(&audio(), request, true)
                } else {
                    Reply::status(404)
                }
            }
        })
        .await
    }

    #[tokio::test]
    async fn la_busqueda_manda_la_consulta_con_el_perfil_web_y_devuelve_la_pista() {
        let server = serve(|_| {
            |_: &Request| {
                Reply::json(
                    200,
                    &json!({ "contents": [{ "videoRenderer": {
                        "videoId": ID, "title": { "simpleText": "Canción" },
                        "ownerText": { "runs": [{ "text": "Canal" }] },
                        "lengthText": { "simpleText": "3:32" }
                    } }] }),
                )
            }
        })
        .await;
        let track = client(&server, 10).search("mi canción").await.unwrap();
        assert_eq!((track.id.as_str(), track.title.as_str()), (ID, "Canción"));
        assert_eq!(track.duration, Duration::from_secs(212));
        let request = &server.requests()[0];
        assert_eq!(request.method, "POST");
        assert!(request.path.starts_with("/youtubei/v1/search"));
        assert_eq!(
            request.headers["x-youtube-client-name"],
            SEARCH_CLIENT.header_id
        );
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["query"], "mi canción");
        assert_eq!(body["params"], SEARCH_VIDEOS_ONLY);
        assert_eq!(body["context"]["client"]["clientName"], "WEB");
    }

    #[tokio::test]
    async fn una_busqueda_sin_resultados_no_encuentra_la_pista() {
        let server = serve(|_| |_: &Request| Reply::json(200, &json!({}))).await;
        assert_eq!(
            client(&server, 10).search("nada").await.unwrap_err(),
            TrackSourceError::NotFound
        );
    }

    #[tokio::test]
    async fn la_consulta_de_un_video_usa_el_perfil_de_audio() {
        let server = media_server(Some(23)).await;
        let found = client(&server, 10).lookup(&id()).await.unwrap();
        assert_eq!(found.title, "Título");
        let player = server
            .requests()
            .into_iter()
            .find(|request| request.path.starts_with("/youtubei/v1/player"))
            .unwrap();
        let body: Value = serde_json::from_slice(&player.body).unwrap();
        assert_eq!(body["videoId"], ID);
        assert_eq!(body["context"]["client"]["clientName"], VISIONOS.name);
    }

    #[tokio::test]
    async fn el_audio_se_pide_con_las_cabeceras_del_sitio_y_sin_compresion() {
        let server = media_server(Some(23)).await;
        client(&server, 100).open(&track(), 1024).await.unwrap();
        let media = server
            .requests()
            .into_iter()
            .find(|request| request.path.starts_with("/media"))
            .unwrap();
        assert_eq!(media.headers["origin"], "https://www.youtube.com");
        assert_eq!(media.headers["referer"], "https://www.youtube.com/");
        assert_eq!(media.headers["accept-encoding"], "identity");
        assert_eq!(media.headers["user-agent"], VISIONOS.user_agent);
    }

    #[test]
    fn los_rangos_de_audio_son_de_un_mebibyte() {
        assert_eq!(Tuning::DEFAULT.chunk_bytes, 1_048_576);
    }

    #[tokio::test]
    async fn el_reproductor_se_pide_con_un_cpn_distinto_cada_vez_y_el_contexto_de_reproduccion() {
        let server = media_server(Some(23)).await;
        let client = client(&server, 10);
        client.lookup(&id()).await.unwrap();
        client.lookup(&id()).await.unwrap();
        let bodies: Vec<Value> = server
            .requests()
            .iter()
            .filter(|request| request.path.starts_with("/youtubei/v1/player"))
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect();
        let cpns: Vec<&str> = bodies
            .iter()
            .map(|body| body["cpn"].as_str().unwrap())
            .collect();
        assert_eq!(cpns.len(), 2);
        assert_ne!(cpns[0], cpns[1]);
        for cpn in cpns {
            assert_eq!(cpn.len(), 16);
            assert!(
                cpn.bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            );
        }
        let playback = &bodies[0]["playbackContext"]["contentPlaybackContext"];
        assert_eq!(playback["vis"], 0);
        assert_eq!(playback["lactMilliseconds"], "-1");
    }

    const VISITOR: &str = "CgtVisitanteInicial12345";
    const ISSUED: &str = "CgtVisitanteEmitido67890";

    /// Responde `sw.js_data` con un visitante y el reproductor según `player`.
    fn visitor_page() -> Reply {
        Reply {
            status: 200,
            headers: Vec::new(),
            body: format!(r#")]}}'\n[[["US"],"{VISITOR}"]]"#).into_bytes(),
        }
    }

    fn visitor_of(request: &Request) -> Option<String> {
        request.headers.get("x-goog-visitor-id").cloned()
    }

    #[tokio::test]
    async fn el_visitante_se_pide_una_vez_y_va_en_el_contexto_y_en_la_cabecera() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/sw.js_data") {
                    visitor_page()
                } else if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, Some(23)))
                } else {
                    ranged(&audio(), request, true)
                }
            }
        })
        .await;
        let client = client(&server, 10);
        client.lookup(&id()).await.unwrap();
        client.lookup(&id()).await.unwrap();
        assert_eq!(server.count("/sw.js_data"), 1, "se recuerda");
        for player in server
            .requests()
            .iter()
            .filter(|request| request.path.starts_with("/youtubei/v1/player"))
        {
            let body: Value = serde_json::from_slice(&player.body).unwrap();
            assert_eq!(body["context"]["client"]["visitorData"], VISITOR);
            assert_eq!(visitor_of(player).as_deref(), Some(VISITOR));
        }
    }

    #[tokio::test]
    async fn si_no_hay_visitante_el_audio_se_pide_igual_y_sin_el() {
        let server = media_server(Some(23)).await;
        client(&server, 10).lookup(&id()).await.unwrap();
        let player = server
            .requests()
            .into_iter()
            .find(|request| request.path.starts_with("/youtubei/v1/player"))
            .unwrap();
        assert_eq!(visitor_of(&player), None);
        let body: Value = serde_json::from_slice(&player.body).unwrap();
        assert!(body["context"]["client"].get("visitorData").is_none());
    }

    #[tokio::test]
    async fn si_youtube_rechaza_al_visitante_se_adopta_el_que_emite_y_se_repite_una_vez() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/sw.js_data") {
                    visitor_page()
                } else if request.path.starts_with("/youtubei/v1/player") {
                    if visitor_of(request).as_deref() == Some(ISSUED) {
                        Reply::json(200, &player_json(&media, Some(23)))
                    } else {
                        Reply::json(
                            200,
                            &json!({
                                "playabilityStatus": { "status": "LOGIN_REQUIRED" },
                                "responseContext": { "visitorData": ISSUED }
                            }),
                        )
                    }
                } else {
                    ranged(&audio(), request, true)
                }
            }
        })
        .await;
        let client = client(&server, 10);
        client.lookup(&id()).await.unwrap();
        let seen: Vec<Option<String>> = server
            .requests()
            .iter()
            .filter(|request| request.path.starts_with("/youtubei/v1/player"))
            .map(visitor_of)
            .collect();
        assert_eq!(seen, [Some(VISITOR.to_owned()), Some(ISSUED.to_owned())]);
        // El visitante adoptado se queda para las peticiones siguientes.
        client.lookup(&id()).await.unwrap();
        assert_eq!(server.count("/sw.js_data"), 1);
        assert_eq!(server.count("/youtubei/v1/player"), 3);
    }

    #[tokio::test]
    async fn un_visitante_emitido_igual_al_usado_no_repite_la_peticion() {
        let server = serve(|_| {
            |request: &Request| {
                if request.path.starts_with("/sw.js_data") {
                    visitor_page()
                } else if let Some(reply) = serve_player_pages(request) {
                    reply
                } else {
                    Reply::json(
                        200,
                        &json!({
                            "playabilityStatus": { "status": "LOGIN_REQUIRED" },
                            "responseContext": { "visitorData": VISITOR }
                        }),
                    )
                }
            }
        })
        .await;
        assert!(client(&server, 10).lookup(&id()).await.is_err());
        assert_eq!(
            server.count("/youtubei/v1/player"),
            PLAYER_CLIENTS.len(),
            "una petición por cliente, sin repetir"
        );
    }

    #[tokio::test]
    async fn un_video_que_youtube_no_reconoce_no_se_encuentra() {
        let server = serve(|_| {
            |_: &Request| Reply::json(200, &json!({ "playabilityStatus": { "status": "ERROR" } }))
        })
        .await;
        assert_eq!(
            client(&server, 10).lookup(&id()).await.unwrap_err(),
            TrackSourceError::NotFound
        );
    }

    #[tokio::test]
    async fn un_error_http_de_la_api_se_reporta_sin_direcciones() {
        let server = serve(|_| |_: &Request| Reply::status(500)).await;
        let error = client(&server, 10).lookup(&id()).await.unwrap_err();
        assert_eq!(
            error,
            TrackSourceError::Network("YouTube respondió 500".into())
        );
    }

    #[tokio::test]
    async fn el_audio_se_lee_por_rangos_y_se_reensambla_entero() {
        let server = media_server(Some(23)).await;
        let audio_in = client(&server, 10).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        let ranges: Vec<_> = server
            .requests()
            .iter()
            .filter(|request| request.path.starts_with("/media"))
            .map(|request| request.headers["range"].clone())
            .collect();
        assert_eq!(ranges, ["bytes=0-9", "bytes=10-19", "bytes=20-22"]);
        assert_eq!(server.count("/youtubei/v1/player"), 1);
    }

    #[tokio::test]
    async fn un_audio_anunciado_mas_grande_que_el_maximo_no_se_descarga() {
        let server = media_server(Some(23)).await;
        let error = client(&server, 10).open(&track(), 10).await.unwrap_err();
        assert_eq!(error, TrackSourceError::TooLarge { max_bytes: 10 });
        assert_eq!(server.count("/media"), 0);
    }

    #[tokio::test]
    async fn un_audio_que_resulta_mas_grande_de_lo_anunciado_se_corta() {
        let server = media_server(None).await;
        let error = client(&server, 10).open(&track(), 15).await.unwrap_err();
        assert_eq!(error, TrackSourceError::TooLarge { max_bytes: 15 });
    }

    #[tokio::test]
    async fn sin_tamano_conocido_el_audio_termina_en_el_primer_rango_corto() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, None))
                } else {
                    ranged(&audio(), request, false)
                }
            }
        })
        .await;
        let audio_in = client(&server, 10).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        assert_eq!(server.count("/media"), 3);
    }

    #[tokio::test]
    async fn si_el_servidor_ignora_el_rango_y_manda_todo_se_toma_entero() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, Some(23)))
                } else {
                    Reply {
                        status: 200,
                        headers: Vec::new(),
                        body: audio(),
                    }
                }
            }
        })
        .await;
        let audio_in = client(&server, 10).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        assert_eq!(server.count("/media"), 1);
    }

    #[tokio::test]
    async fn un_audio_entero_mas_grande_que_el_maximo_se_rechaza_por_su_cabecera() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, None))
                } else {
                    Reply {
                        status: 200,
                        headers: Vec::new(),
                        body: audio(),
                    }
                }
            }
        })
        .await;
        let error = client(&server, 100).open(&track(), 8).await.unwrap_err();
        assert!(matches!(error, TrackSourceError::TooLarge { .. }));
    }

    #[tokio::test]
    async fn si_la_direccion_caduca_se_pide_de_nuevo_y_se_sigue() {
        let players = Arc::new(AtomicUsize::new(0));
        let server = serve({
            let players = Arc::clone(&players);
            move |addr| {
                move |request: &Request| {
                    if request.path.starts_with("/youtubei/v1/player") {
                        let n = players.fetch_add(1, Ordering::SeqCst) + 1;
                        Reply::json(
                            200,
                            &player_json(&format!("http://{addr}/media-{n}"), Some(23)),
                        )
                    } else if request.path.starts_with("/media-1") {
                        Reply::status(403)
                    } else {
                        ranged(&audio(), request, true)
                    }
                }
            }
        })
        .await;
        let audio_in = client(&server, 10).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        assert_eq!(players.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn si_la_direccion_renovada_tambien_falla_se_rinde() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if let Some(reply) = serve_player_pages(request) {
                    reply
                } else if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, Some(23)))
                } else {
                    Reply::status(403)
                }
            }
        })
        .await;
        let error = client(&server, 10).open(&track(), 1024).await.unwrap_err();
        assert!(
            matches!(error, TrackSourceError::Unavailable(text) if text == "YouTube rechazó la descarga del audio (403)")
        );
        assert_eq!(
            server.count("/youtubei/v1/player"),
            PLAYER_CLIENTS.len(),
            "uno por cada cliente de la lista"
        );
    }

    #[tokio::test]
    async fn un_error_del_servidor_de_audio_se_reintenta() {
        let failures = Arc::new(AtomicUsize::new(0));
        let server = serve({
            let failures = Arc::clone(&failures);
            move |addr| {
                let media = format!("http://{addr}/media");
                move |request: &Request| {
                    if request.path.starts_with("/youtubei/v1/player") {
                        Reply::json(200, &player_json(&media, Some(23)))
                    } else if request.path.starts_with("/sw.js_data") {
                        Reply::status(404)
                    } else if failures.fetch_add(1, Ordering::SeqCst) < 2 {
                        Reply::status(503)
                    } else {
                        ranged(&audio(), request, true)
                    }
                }
            }
        })
        .await;
        let audio_in = client(&server, 100).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        assert_eq!(server.count("/media"), 3);
    }

    #[tokio::test]
    async fn si_los_reintentos_se_agotan_el_error_es_de_red() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, Some(23)))
                } else {
                    Reply::status(500)
                }
            }
        })
        .await;
        let error = client(&server, 100).open(&track(), 1024).await.unwrap_err();
        assert!(matches!(error, TrackSourceError::Network(_)));
        assert_eq!(server.count("/media"), 3);
    }

    #[tokio::test]
    async fn un_rango_vacio_es_una_respuesta_ilegible() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, Some(23)))
                } else {
                    Reply::status(206)
                }
            }
        })
        .await;
        let error = client(&server, 10).open(&track(), 1024).await.unwrap_err();
        assert!(matches!(error, TrackSourceError::Unreadable(_)));
    }

    #[tokio::test]
    async fn una_direccion_de_audio_de_otro_host_no_se_pide() {
        let server = serve(|_| {
            |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(
                        200,
                        &player_json("https://evil.example/audio.m4a", Some(23)),
                    )
                } else {
                    Reply::status(500)
                }
            }
        })
        .await;
        let error = client(&server, 10).open(&track(), 1024).await.unwrap_err();
        assert!(matches!(error, TrackSourceError::Unavailable(text) if text.contains("host")));
        assert_eq!(server.count("/media"), 0);
    }

    #[tokio::test]
    async fn una_redireccion_a_otro_host_se_rechaza() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            let port = addr.port();
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, Some(23)))
                } else {
                    Reply {
                        status: 302,
                        headers: vec![(
                            "Location".into(),
                            format!("http://localhost:{port}/media"),
                        )],
                        body: Vec::new(),
                    }
                }
            }
        })
        .await;
        let error = client(&server, 10).open(&track(), 1024).await.unwrap_err();
        assert!(matches!(error, TrackSourceError::Network(text) if text.contains("redirección")));
    }

    #[tokio::test]
    async fn una_redireccion_al_mismo_host_se_sigue() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    Reply::json(200, &player_json(&media, Some(23)))
                } else if request.path.starts_with("/media-final") {
                    ranged(&audio(), request, true)
                } else {
                    Reply {
                        status: 302,
                        headers: vec![("Location".into(), "/media-final".into())],
                        body: Vec::new(),
                    }
                }
            }
        })
        .await;
        let audio_in = client(&server, 100).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
    }

    fn client_name_of(request: &Request) -> String {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        body["context"]["client"]["clientName"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    fn login_required(reason: Option<&str>) -> Reply {
        let mut status = json!({ "status": "LOGIN_REQUIRED" });
        if let Some(reason) = reason {
            status["reason"] = json!(reason);
        }
        Reply::json(200, &json!({ "playabilityStatus": status }))
    }

    #[tokio::test]
    async fn si_el_primer_cliente_exige_sesion_se_prueba_el_siguiente_y_se_usa_su_user_agent() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    if client_name_of(request) == "VISIONOS" {
                        login_required(Some("Sign in to confirm you’re not a bot"))
                    } else {
                        Reply::json(200, &player_json(&media, Some(23)))
                    }
                } else {
                    ranged(&audio(), request, true)
                }
            }
        })
        .await;
        let audio_in = client(&server, 100).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        let requests = server.requests();
        let clients: Vec<String> = requests
            .iter()
            .filter(|request| request.path.starts_with("/youtubei/v1/player"))
            .map(client_name_of)
            .collect();
        assert_eq!(clients, ["VISIONOS", "IOS_PRODUCER"]);
        let media = requests
            .iter()
            .find(|request| request.path.starts_with("/media"))
            .unwrap();
        assert_eq!(media.headers["user-agent"], IOS_PRODUCER.user_agent);
    }

    #[tokio::test]
    async fn si_el_reproductor_responde_4xx_a_un_cliente_se_prueba_el_siguiente() {
        let server = serve(|addr| {
            let media = format!("http://{addr}/media");
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    if client_name_of(request) == "VISIONOS" {
                        Reply::status(400)
                    } else {
                        Reply::json(200, &player_json(&media, Some(23)))
                    }
                } else {
                    ranged(&audio(), request, true)
                }
            }
        })
        .await;
        let audio_in = client(&server, 100).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
    }

    #[tokio::test]
    async fn un_429_del_reproductor_no_se_prueba_con_otro_cliente() {
        let server = serve(|_| |_: &Request| Reply::status(429)).await;
        let error = client(&server, 100).open(&track(), 1024).await.unwrap_err();
        assert_eq!(
            error,
            TrackSourceError::Network("YouTube respondió 429".into())
        );
        assert_eq!(server.count("/youtubei/v1/player"), 1);
    }

    #[tokio::test]
    async fn si_el_servidor_de_audio_rechaza_al_primer_cliente_se_pasa_al_siguiente() {
        let server = serve(|addr| {
            move |request: &Request| {
                if request.path.starts_with("/youtubei/v1/player") {
                    let media = if client_name_of(request) == "VISIONOS" {
                        format!("http://{addr}/rejected")
                    } else {
                        format!("http://{addr}/media")
                    };
                    Reply::json(200, &player_json(&media, Some(23)))
                } else if request.path.starts_with("/rejected") {
                    Reply::status(403)
                } else {
                    ranged(&audio(), request, true)
                }
            }
        })
        .await;
        let audio_in = client(&server, 10).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        assert_eq!(
            server.count("/rejected"),
            1,
            "un solo intento con el primero"
        );
        assert_eq!(server.count("/youtubei/v1/player"), 2);
    }

    #[tokio::test]
    async fn una_caducidad_a_mitad_de_descarga_renueva_con_el_mismo_cliente_una_vez() {
        let ranges = Arc::new(AtomicUsize::new(0));
        let server = serve({
            let ranges = Arc::clone(&ranges);
            move |addr| {
                move |request: &Request| {
                    if request.path.starts_with("/youtubei/v1/player") {
                        Reply::json(200, &player_json(&format!("http://{addr}/media"), Some(23)))
                    } else if request.path.starts_with("/sw.js_data") {
                        Reply::status(404)
                    } else if ranges.fetch_add(1, Ordering::SeqCst) == 1 {
                        Reply::status(403)
                    } else {
                        ranged(&audio(), request, true)
                    }
                }
            }
        })
        .await;
        let audio_in = client(&server, 10).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        let names: Vec<String> = server
            .requests()
            .iter()
            .filter(|request| request.path.starts_with("/youtubei/v1/player"))
            .map(client_name_of)
            .collect();
        assert_eq!(names, ["VISIONOS", "VISIONOS"]);
    }

    #[tokio::test]
    async fn si_ningun_cliente_sirve_el_audio_el_error_es_el_del_primero_con_su_motivo() {
        let server = serve(|_| {
            |request: &Request| {
                serve_player_pages(request)
                    .unwrap_or_else(|| login_required(Some("Sign in to confirm")))
            }
        })
        .await;
        let error = client(&server, 10).lookup(&id()).await.unwrap_err();
        assert_eq!(
            error,
            TrackSourceError::Unavailable(
                "YouTube exige iniciar sesión: Sign in to confirm".into()
            )
        );
        assert_eq!(
            server.count("/youtubei/v1/player"),
            PLAYER_CLIENTS.len(),
            "todos los clientes"
        );
    }

    #[tokio::test]
    async fn un_video_inexistente_o_un_fallo_de_red_no_prueban_otros_clientes() {
        let missing = serve(|_| {
            |_: &Request| Reply::json(200, &json!({ "playabilityStatus": { "status": "ERROR" } }))
        })
        .await;
        assert_eq!(
            client(&missing, 10).lookup(&id()).await.unwrap_err(),
            TrackSourceError::NotFound
        );
        assert_eq!(missing.count("/youtubei/v1/player"), 1);

        let broken = serve(|_| |_: &Request| Reply::status(500)).await;
        assert!(matches!(
            client(&broken, 10).lookup(&id()).await.unwrap_err(),
            TrackSourceError::Network(_)
        ));
        assert_eq!(broken.count("/youtubei/v1/player"), 1);
    }

    #[test]
    fn el_content_range_da_el_tamano_total() {
        assert_eq!(parse_content_range_total("bytes 0-99/1000"), Some(1000));
        assert_eq!(parse_content_range_total("bytes 0-99/*"), None);
        assert_eq!(parse_content_range_total("basura"), None);
    }

    /// Servidor donde solo el cliente embebido sirve audio, con la firma cifrada y el parámetro
    /// `n` por reescribir; el servidor de medios solo entrega si llegan ya descifrados.
    async fn embedded_server() -> FakeServer {
        ciphered_server("WEB_EMBEDDED_PLAYER").await
    }

    /// Como [`embedded_server`], pero sirve el cliente que se diga.
    async fn ciphered_server(serving: &'static str) -> FakeServer {
        serve(|addr| {
            move |request: &Request| {
                if let Some(reply) = serve_player_pages(request) {
                    return reply;
                }
                if request.path.starts_with("/youtubei/v1/player") {
                    if client_name_of(request) != serving {
                        return login_required(Some("Sign in to confirm"));
                    }
                    let cipher = format!(
                        "s=abcdefgh&sp=sig&url=http%3A%2F%2F{addr}%2Fmedia%3Fid%3D1%26n%3Dabc"
                    );
                    let mut response = player_json("unused", Some(23));
                    response["streamingData"]["adaptiveFormats"] = json!([{
                        "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                        "signatureCipher": cipher,
                        "bitrate": 128_000,
                        "contentLength": "23"
                    }]);
                    Reply::json(200, &response)
                } else if request.path.starts_with("/media")
                    && request.path.contains("sig=hgfedcba")
                    && request.path.contains("n=abcX")
                {
                    ranged(&audio(), request, true)
                } else {
                    Reply::status(403)
                }
            }
        })
        .await
    }

    #[tokio::test]
    async fn el_cliente_embebido_descifra_la_firma_y_reescribe_n_con_el_script_del_reproductor() {
        let server = embedded_server().await;
        let audio_in = client(&server, 100).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        let embedded = server
            .requests()
            .into_iter()
            .find(|r| {
                r.path.starts_with("/youtubei/v1/player")
                    && client_name_of(r) == "WEB_EMBEDDED_PLAYER"
            })
            .unwrap();
        let body: Value = serde_json::from_slice(&embedded.body).unwrap();
        assert_eq!(
            body["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
            20123
        );
        // Los clientes sin cifrado no piden el timestamp ni el script.
        let first = server
            .requests()
            .into_iter()
            .find(|r| r.path.starts_with("/youtubei/v1/player"))
            .unwrap();
        let first_body: Value = serde_json::from_slice(&first.body).unwrap();
        assert!(
            first_body["playbackContext"]["contentPlaybackContext"]
                .get("signatureTimestamp")
                .is_none()
        );
    }

    #[tokio::test]
    async fn el_cliente_de_tv_samsung_tambien_descifra_con_el_script_del_reproductor() {
        let server = ciphered_server("TVHTML5").await;
        let audio_in = client(&server, 100).open(&track(), 1024).await.unwrap();
        assert_eq!(audio_in.as_bytes(), audio().as_slice());
        let tv = server
            .requests()
            .into_iter()
            .find(|r| r.path.starts_with("/youtubei/v1/player") && client_name_of(r) == "TVHTML5")
            .unwrap();
        let body: Value = serde_json::from_slice(&tv.body).unwrap();
        assert_eq!(
            body["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
            20123
        );
        assert!(body["context"].get("thirdParty").is_none());
        // El embebido no llegó a pedirse: TV Samsung sirvió antes.
        assert!(!server.requests().iter().any(|r| {
            r.path.starts_with("/youtubei/v1/player") && client_name_of(r) == "WEB_EMBEDDED_PLAYER"
        }));
    }

    #[tokio::test]
    async fn el_script_del_reproductor_se_pide_una_sola_vez_para_varias_pistas() {
        let server = embedded_server().await;
        let client = client(&server, 100);
        client.open(&track(), 1024).await.unwrap();
        client.open(&track(), 1024).await.unwrap();
        assert_eq!(server.count("/iframe_api"), 1);
        assert_eq!(server.count("/s/player/"), 1);
    }

    #[tokio::test]
    async fn si_no_se_puede_leer_el_script_el_cliente_embebido_se_salta() {
        let server = serve(|_| {
            |request: &Request| {
                if request.path.starts_with("/iframe_api") {
                    Reply::status(404)
                } else {
                    login_required(Some("Sign in to confirm"))
                }
            }
        })
        .await;
        let error = client(&server, 10).lookup(&id()).await.unwrap_err();
        assert_eq!(
            error,
            TrackSourceError::Unavailable(
                "YouTube exige iniciar sesión: Sign in to confirm".into()
            )
        );
        // VISIONOS e IOS_PRODUCER piden el reproductor; TV Samsung y el embebido no llegaron a
        // pedirlo, y cada uno intentó averiguar el identificador del script.
        assert_eq!(server.count("/youtubei/v1/player"), 2);
        assert_eq!(server.count("/iframe_api"), 2);
    }

    #[tokio::test]
    async fn un_script_ilegible_se_recuerda_y_no_se_vuelve_a_pedir() {
        let server = serve(|_| {
            |request: &Request| {
                if request.path.starts_with("/iframe_api") {
                    serve_player_pages(request).unwrap()
                } else if request.path.starts_with("/s/player/") {
                    Reply {
                        status: 200,
                        headers: Vec::new(),
                        body: b"BROKEN".to_vec(),
                    }
                } else {
                    login_required(None)
                }
            }
        })
        .await;
        let client = client(&server, 10);
        let _ = client.lookup(&id()).await;
        let _ = client.lookup(&id()).await;
        assert_eq!(server.count("/s/player/"), 1);
    }

    #[test]
    fn el_parametro_de_la_consulta_se_reemplaza_o_se_anade_sin_tocar_el_resto() {
        assert_eq!(
            with_query_param("https://a.googlevideo.com/v?x=1&n=old&y=%2C", "n", "new").unwrap(),
            "https://a.googlevideo.com/v?x=1&n=new&y=%2C"
        );
        assert_eq!(
            with_query_param("https://a.googlevideo.com/v?x=1", "sig", "a=b%c").unwrap(),
            "https://a.googlevideo.com/v?x=1&sig=a%3Db%25c"
        );
        assert_eq!(
            with_query_param("https://a.googlevideo.com/v", "sig", "z").unwrap(),
            "https://a.googlevideo.com/v?sig=z"
        );
        assert!(with_query_param("no es una url", "n", "x").is_err());
    }

    #[test]
    fn el_valor_de_un_parametro_sale_decodificado() {
        assert_eq!(
            query_param("https://a.com/v?n=a%2Bb&x=1", "n").as_deref(),
            Some("a+b")
        );
        assert_eq!(query_param("https://a.com/v?x=1", "n"), None);
    }
}
