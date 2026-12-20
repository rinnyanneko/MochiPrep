//! A local HTTP server standing in for a release's downloads.
#![allow(dead_code)] // Not every test file needs all of it.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{header, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

/// A path under it always redirects to a plain-HTTP host that is not loopback.
pub const MOVED: &str = "/moved";

pub type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// What the local server answers, by path, and every path asked for.
#[derive(Clone, Default)]
pub struct Files {
    pub bodies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
    /// A path whose next request waits: the first sender is told it arrived, and the
    /// answer goes out once the second receiver hears or its sender is dropped.
    holds: Arc<Mutex<HashMap<String, Hold>>>,
}

impl Files {
    pub fn put(&self, path: &str, body: Vec<u8>) {
        self.bodies.lock().unwrap().insert(path.to_string(), body);
    }

    pub fn remove(&self, path: &str) {
        self.bodies.lock().unwrap().remove(path);
    }

    pub fn asked_for(&self, path: &str) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|p| *p == path)
            .count()
    }

    /// Holds the next request for `path`: returns when it arrived, and what lets it go.
    pub fn hold(&self, path: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, reached_rx) = oneshot::channel();
        let (release_tx, release) = oneshot::channel();
        self.holds
            .lock()
            .unwrap()
            .insert(path.to_string(), (reached, release));
        (reached_rx, release_tx)
    }

    pub fn asked_any(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

async fn serve_file(State(files): State<Files>, uri: Uri) -> Response {
    let path = uri.path().to_string();
    files.asked.lock().unwrap().push(path.clone());
    let hold = files.holds.lock().unwrap().remove(&path);
    if let Some((reached, release)) = hold {
        let _ = reached.send(());
        let _ = release.await;
    }
    if let Some(moved) = path.strip_prefix(MOVED) {
        let location = format!("http://example.invalid{moved}");
        return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
    }
    match files.bodies.lock().unwrap().get(&path) {
        Some(body) => (StatusCode::OK, body.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn start_server(files: Files) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new().fallback(serve_file).with_state(files);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
