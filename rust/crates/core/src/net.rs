// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP client shared by feeds, search, artwork and downloads.
//!
//! TLS is rustls with the aws-lc-rs provider (D29) and the system trust store via
//! rustls-platform-verifier (D16). On Android the verifier must be initialised through
//! the JNI shim in `podist-ffi` before the first request.

/// Network failure. The message is safe to show to the user.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    /// Shows the whole cause chain: reqwest's own message hides the reason
    /// (e.g. "error sending request" without the TLS or DNS failure behind it).
    #[error("network error: {}", chain(.0))]
    Http(#[from] reqwest::Error),
}

/// `error: cause: cause ...`
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        out.push_str(": ");
        out.push_str(&s.to_string());
        source = s.source();
    }
    out
}

/// An HTTP client. Cheap to clone; clones share one connection pool.
#[derive(Debug, Clone)]
pub struct Http {
    client: reqwest::Client,
}

impl Http {
    /// Builds a client that sends `user_agent` on every request.
    ///
    /// # Errors
    /// Returns [`NetError`] if the TLS backend can't be initialised.
    pub fn new(user_agent: &str) -> Result<Self, NetError> {
        let client = reqwest::Client::builder().user_agent(user_agent).build()?;
        Ok(Self { client })
    }

    /// Sends a GET to `url` and returns the HTTP status code.
    ///
    /// # Errors
    /// Returns [`NetError`] on connection, TLS or protocol failure. HTTP error statuses
    /// are returned as codes, not errors.
    pub async fn status(&self, url: &str) -> Result<u16, NetError> {
        Ok(self.client.get(url).send().await?.status().as_u16())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Serves one request with `response` and returns the request head it received.
    async fn serve_once(response: &'static [u8]) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            // TCP may split the head; read until the blank line that ends it.
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0, "client closed before sending the request head");
                head.extend_from_slice(&buf[..n]);
            }
            sock.write_all(response).await.unwrap();
            String::from_utf8_lossy(&head).into_owned()
        });
        (url, handle)
    }

    #[tokio::test]
    async fn returns_status_and_sends_user_agent() {
        let (url, server) = serve_once(
            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let http = Http::new("podist-test/1").unwrap();
        assert_eq!(http.status(&url).await.unwrap(), 204);
        let request = server.await.unwrap().to_ascii_lowercase();
        assert!(request.contains("user-agent: podist-test/1"), "{request}");
    }

    #[tokio::test]
    async fn error_statuses_are_codes_not_errors() {
        let (url, _server) =
            serve_once(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        assert_eq!(Http::new("t").unwrap().status(&url).await.unwrap(), 404);
    }

    #[tokio::test]
    async fn connection_failure_is_a_network_error() {
        // Nothing can ever accept on port 0, unlike a freed port another test may reuse.
        let err = Http::new("t")
            .unwrap()
            .status("http://127.0.0.1:0/")
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Http(_)));
        let msg = err.to_string();
        assert!(msg.starts_with("network error: "), "{msg}");
        // The cause chain is included, not just reqwest's top-level message.
        assert!(msg.matches(": ").count() >= 2, "{msg}");
    }
}
