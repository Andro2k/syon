//! Carátulas de la música: baja la miniatura de una pista del CDN de YouTube y la guarda en
//! `<caché>/covers/<id del vídeo>.<extensión>`. Con el archivo ya guardado no vuelve a pedir nada.
//!
//! Solo pide direcciones de los CDN de YouTube ([`is_trusted_cover_url`]) y nombra el archivo con el identificador del
//! vídeo, que ya viene validado (ASCII, dígitos, `-` y `_`): nada que escriba un espectador llega a ser una ruta. Aplica
//! las mismas reglas que el almacén de emotes: no sigue redirecciones, limita el tamaño y guarda en un temporal que
//! renombra al terminar.

use crate::{
    sniff::{EXTENSIONS, extension},
    store::{CONNECT_TIMEOUT, REQUEST_TIMEOUT, USER_AGENT, download_bytes, storage},
};
use reqwest::{Client, Error as ReqwestError, redirect::Policy};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use syon_app::{
    CoverStore, ImageError, ImageFuture, VideoId, cover_download_url, is_trusted_cover_url,
};
use tokio::fs;

/// Carpeta de las carátulas dentro de la caché.
const COVERS_DIR: &str = "covers";

/// Almacén de carátulas en disco que las baja con `reqwest`.
#[derive(Debug)]
pub struct HttpCoverStore {
    client: Client,
    root: PathBuf,
    temp_counter: AtomicU64,
}

impl HttpCoverStore {
    /// Almacén en `<cache_dir>/covers`. Falla solo si no se puede crear el cliente HTTP.
    pub fn new(cache_dir: &Path) -> Result<Self, ReqwestError> {
        let client = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()?;
        Ok(Self {
            client,
            root: cache_dir.join(COVERS_DIR),
            temp_counter: AtomicU64::new(0),
        })
    }

    /// La carátula de `id` si ya está en la caché, con cualquiera de las extensiones que se guardan.
    async fn cached(&self, id: &VideoId) -> Option<PathBuf> {
        for ext in EXTENSIONS {
            let path = self.root.join(format!("{id}.{ext}"));
            if fs::try_exists(&path).await.unwrap_or(false) {
                return Some(path);
            }
        }
        None
    }

    /// Guarda `bytes` en un temporal y lo renombra: la caché no tiene archivos a medias.
    async fn store(
        &self,
        id: &VideoId,
        extension: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, ImageError> {
        fs::create_dir_all(&self.root).await.map_err(storage)?;
        let target = self.root.join(format!("{id}.{extension}"));
        let number = self.temp_counter.fetch_add(1, Ordering::Relaxed);
        let temp = self.root.join(format!("{id}.{number}.part"));
        if let Err(error) = fs::write(&temp, bytes).await {
            let _ = fs::remove_file(&temp).await;
            return Err(storage(error));
        }
        if let Err(error) = fs::rename(&temp, &target).await {
            let _ = fs::remove_file(&temp).await;
            // En Windows el renombrado falla si otra descarga de la misma carátula ya dejó el archivo: sirve ese.
            if fs::try_exists(&target).await.unwrap_or(false) {
                return Ok(target);
            }
            return Err(storage(error));
        }
        Ok(target)
    }

    /// La carátula de `id`: de la caché o bajada de `url`, sin comprobar de quién es la dirección.
    async fn load(&self, id: &VideoId, url: &str) -> Result<PathBuf, ImageError> {
        if let Some(path) = self.cached(id).await {
            return Ok(path);
        }
        let bytes = download_bytes(&self.client, url).await?;
        let extension = extension(&bytes).ok_or(ImageError::NotAnImage)?;
        self.store(id, extension, &bytes).await
    }

    async fn load_trusted(&self, id: &VideoId, url: &str) -> Result<PathBuf, ImageError> {
        if !is_trusted_cover_url(url) {
            return Err(ImageError::Unreachable(
                "la dirección de la carátula no es de YouTube".to_owned(),
            ));
        }
        self.load(id, &cover_download_url(url)).await
    }
}

impl CoverStore for HttpCoverStore {
    fn fetch<'a>(&'a self, id: &'a VideoId, url: &'a str) -> ImageFuture<'a> {
        Box::pin(self.load_trusted(id, url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{FakeServer, Reply, TempDir};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-resto-de-la-imagen-";

    fn id() -> VideoId {
        VideoId::parse("dQw4w9WgXcQ").expect("identificador válido")
    }

    fn store(dir: &Path) -> HttpCoverStore {
        HttpCoverStore::new(dir).expect("el cliente se construye")
    }

    #[tokio::test]
    async fn baja_la_caratula_y_la_guarda_con_el_id_del_video() {
        let dir = TempDir::new();
        let server = FakeServer::start(vec![Reply::ok(PNG)]).await;
        let url = format!("{}/c", server.url());

        let path = store(dir.path()).load(&id(), &url).await.unwrap();

        assert_eq!(path, dir.path().join("covers").join("dQw4w9WgXcQ.png"));
        assert_eq!(std::fs::read(path).unwrap(), PNG);
    }

    #[tokio::test]
    async fn con_la_caratula_guardada_no_vuelve_a_pedir_nada() {
        let dir = TempDir::new();
        let server = FakeServer::start(vec![Reply::ok(PNG)]).await;
        let url = format!("{}/c", server.url());
        let store = store(dir.path());
        let first = store.load(&id(), &url).await.unwrap();

        // El servidor ya no tiene más respuestas: si volviera a pedir, fallaría.
        let second = store.load(&id(), &url).await.unwrap();

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn lo_que_no_es_una_imagen_no_se_guarda() {
        let dir = TempDir::new();
        let server = FakeServer::start(vec![Reply::ok(b"<html>no soy una imagen</html>")]).await;
        let url = format!("{}/c", server.url());

        let result = store(dir.path()).load(&id(), &url).await;

        assert_eq!(result, Err(ImageError::NotAnImage));
        assert!(!dir.path().join("covers").join("dQw4w9WgXcQ.png").exists());
    }

    #[tokio::test]
    async fn una_direccion_que_no_es_de_youtube_no_hace_red() {
        let dir = TempDir::new();
        let store = store(dir.path());

        for url in ["http://i.ytimg.com/a.jpg", "https://localhost/a.jpg"] {
            let result = store.fetch(&id(), url).await;
            assert!(matches!(result, Err(ImageError::Unreachable(_))));
        }
    }
}
