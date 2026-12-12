//! Servidor HTTP local de prueba que responde según la ruta y anota las peticiones, para probar el
//! cliente sin red.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// Una petición recibida.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub(crate) method: String,
    /// Ruta con su consulta.
    pub(crate) path: String,
    /// Cabeceras con el nombre en minúsculas.
    pub(crate) headers: HashMap<String, String>,
    pub(crate) body: Vec<u8>,
}

/// Una respuesta fija.
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Reply {
    pub(crate) fn json(status: u16, body: &serde_json::Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_string().into_bytes(),
        }
    }

    pub(crate) fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

/// El servidor en marcha.
pub(crate) struct FakeServer {
    pub(crate) addr: SocketAddr,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FakeServer {
    pub(crate) fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub(crate) fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// Cuántas peticiones llegaron a una ruta que empieza por `prefix`.
    pub(crate) fn count(&self, prefix: &str) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.path.starts_with(prefix))
            .count()
    }
}

/// Levanta el servidor. `make` recibe la dirección en que escucha y devuelve el manejador, para
/// que las respuestas puedan llevar direcciones propias.
pub(crate) async fn serve<H>(make: impl FnOnce(SocketAddr) -> H) -> FakeServer
where
    H: Fn(&Request) -> Reply + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(make(addr));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let handler = Arc::clone(&handler);
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let _ = read_request(stream, &handler, &seen).await;
            });
        }
    });
    FakeServer { addr, requests }
}

async fn read_request<H>(
    mut stream: TcpStream,
    handler: &Arc<H>,
    seen: &Arc<Mutex<Vec<Request>>>,
) -> Option<()>
where
    H: Fn(&Request) -> Reply,
{
    let mut data = Vec::new();
    let mut chunk = [0u8; 2048];
    let (head_end, length) = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..read]);
        if let Some(end) = find(&data, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0usize);
            break (end + 4, length);
        }
    };
    while data.len() < head_end + length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&data[..head_end - 4]).into_owned();
    let mut lines = head.lines();
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_owned();
    let path = first.next()?.to_owned();
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        })
        .collect();
    let request = Request {
        method,
        path,
        headers,
        body: data[head_end..].to_vec(),
    };
    seen.lock().unwrap().push(request.clone());
    let reply = handler(&request);
    let mut out = format!("HTTP/1.1 {} X\r\n", reply.status).into_bytes();
    for (name, value) in &reply.headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n",
            reply.body.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&reply.body);
    let _ = stream.write_all(&out).await;
    let _ = stream.shutdown().await;
    Some(())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Un script de reproductor de mentira: el cliente solo le lee el `signatureTimestamp` y se lo da
/// al solver, que en las pruebas es [`crate::solver::Solver::STUB`] y no lo interpreta.
pub(crate) const PLAYER_SCRIPT: &str = "var cfg={signatureTimestamp:20123,other:1};";

/// Identificador de reproductor que anuncia el servidor falso.
pub(crate) const PLAYER_ID: &str = "ab12cd34";

/// Responde las dos páginas que el cliente pide para leer el script del reproductor (la que nombra
/// el reproductor y el script mismo); `None` si la petición es de otra cosa.
pub(crate) fn serve_player_pages(request: &Request) -> Option<Reply> {
    if request.path.starts_with("/iframe_api") {
        let body = format!(
            r#"var s="https:\/\/www.youtube.com\/s\/player\/{PLAYER_ID}\/www-widgetapi.vflset\/x.js";"#
        );
        Some(Reply {
            status: 200,
            headers: Vec::new(),
            body: body.into_bytes(),
        })
    } else if request.path.starts_with(&format!("/s/player/{PLAYER_ID}/")) {
        Some(Reply {
            status: 200,
            headers: Vec::new(),
            body: PLAYER_SCRIPT.as_bytes().to_vec(),
        })
    } else {
        None
    }
}
