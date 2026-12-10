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

/// Serves `feed` at any path but `/ep.mp3`, and `audio` there with a strong `ETag`,
/// honouring `Range: bytes=<start>-` with a 206; as many connections as come. Returns the
/// base URL and the request heads received so far.
pub async fn serve_audio(
    feed: impl Fn(&str) -> String,
    audio: Vec<u8>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let feed = feed(&url);
    let heads = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&heads);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut buf).await {
                    Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
            let reply = if head.contains("/ep.mp3") {
                let start = head
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="))
                    .and_then(|r| r.split('-').next()?.trim().parse::<usize>().ok());
                let total = audio.len();
                let (status, extra, from) = match start {
                    Some(s) => (
                        "206 Partial Content",
                        format!("Content-Range: bytes {s}-{}/{total}\r\n", total - 1),
                        s,
                    ),
                    None => ("200 OK", String::new(), 0),
                };
                let mut r = format!(
                    "HTTP/1.1 {status}\r\nETag: \"a1\"\r\n{extra}Content-Length: {}\r\n\
                     Connection: close\r\n\r\n",
                    total - from
                )
                .into_bytes();
                r.extend_from_slice(&audio[from..]);
                r
            } else {
                response("200 OK", "", &feed).into_bytes()
            };
            seen.lock().unwrap().push(head);
            // The client may stop reading (a paused download): not an error here.
            tokio::spawn(async move {
                let _ = sock.write_all(&reply).await;
            });
        }
    });
    (url, heads)
}
