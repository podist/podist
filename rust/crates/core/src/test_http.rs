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

/// Version `v` of a dynamically assembled episode (08 DAI test server): different bytes
/// and a different length each time.
pub fn dai_body(v: usize) -> Vec<u8> {
    let len = 40_000 + v * 997;
    (0..len)
        .map(|i| u8::try_from((i * 7 + v * 31) % 251).unwrap_or(0))
        .collect()
}

/// The DAI test server (08, L1): serves `feed` for any path but `/ep.mp3`; there every
/// request gets a new version (`dai_body`, `ETag: "v<n>"`). A `Range` request is, at
/// random, answered whole (If-Range honoured: the file changed) or with a 206 from the new
/// version (If-Range ignored), with its own `ETag` or none; any response may be cut short.
/// `seed` makes a run repeatable.
pub async fn serve_dai(feed: impl Fn(&str) -> String, seed: u64) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let feed = feed(&url);
    tokio::spawn(async move {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut version = 0;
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
            if !head.contains("/ep.mp3") {
                let _ = sock
                    .write_all(response("200 OK", "", &feed).as_bytes())
                    .await;
                continue;
            }
            version += 1;
            let body = dai_body(version);
            let total = body.len();
            let range = head
                .lines()
                .find_map(|l| l.strip_prefix("range: bytes="))
                .and_then(|r| r.split('-').next()?.trim().parse::<usize>().ok())
                .filter(|&s| s < total);
            let etag = if next() % 4 == 0 {
                String::new()
            } else {
                format!("ETag: \"v{version}\"\r\n")
            };
            let (status, extra, from) = match range {
                Some(s) if next() % 2 == 0 => (
                    "206 Partial Content",
                    format!("Content-Range: bytes {s}-{}/{total}\r\n", total - 1),
                    s,
                ),
                _ => ("200 OK", String::new(), 0),
            };
            let mut reply = format!(
                "HTTP/1.1 {status}\r\n{etag}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                total - from
            )
            .into_bytes();
            let payload = &body[from..];
            // Half the responses end early, anywhere in the body.
            let cut = if next() % 2 == 0 {
                usize::try_from(next()).unwrap_or(0) % payload.len().max(1)
            } else {
                payload.len()
            };
            reply.extend_from_slice(&payload[..cut]);
            let _ = sock.write_all(&reply).await;
        }
    });
    url
}
