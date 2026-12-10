// SPDX-License-Identifier: GPL-3.0-or-later
//! A scripted local HTTP server for tests.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serves one connection per response, in order; returns the base URL and the request
/// heads received.
pub async fn serve_seq<R: AsRef<[u8]> + Send + 'static>(
    responses: Vec<R>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    serve_with(|_| responses).await
}

/// Like [`serve_seq`], with responses built from the server's base URL.
pub async fn serve_with<R: AsRef<[u8]> + Send + 'static>(
    responses: impl FnOnce(&str) -> Vec<R>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let responses = responses(&url);
    let handle = tokio::spawn(async move {
        let mut heads = Vec::new();
        for response in responses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0, "client closed before sending the request head");
                head.extend_from_slice(&buf[..n]);
            }
            sock.write_all(response.as_ref()).await.unwrap();
            heads.push(String::from_utf8_lossy(&head).to_ascii_lowercase());
        }
        heads
    });
    (url, handle)
}

pub fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
