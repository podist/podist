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
    /// The server answered with an error status (or redirected without end).
    #[error("server answered HTTP {0}")]
    Status(u16),
    #[error("too many redirects")]
    Redirects,
    #[error("not a web address: {0}")]
    BadUrl(String),
    /// Bigger than any feed: likely an audio file or a stream, not a feed.
    #[error("too large for a feed")]
    TooLarge,
    /// No bytes for [`READ_TIMEOUT`] while waiting for them.
    #[error("the connection stalled")]
    Stalled,
}

/// Validators from an earlier response, for a conditional GET (03).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// A conditional GET's outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// 304: what we have is current. A server may send fresh validators with it.
    NotModified {
        validators: Validators,
        moved_to: Option<String>,
    },
    Body {
        body: Vec<u8>,
        validators: Validators,
        moved_to: Option<String>,
        /// Where the body came from, after every redirect (temporary ones too): what links
        /// in it are relative to.
        url: String,
    },
}

/// Redirects followed before giving up.
const MAX_REDIRECTS: usize = 10;

/// For every request: connecting, and the longest wait for the next bytes.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
pub(crate) const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Per-feed limits (03): the whole fetch, and the body (large feeds run to ~20 MB).
const FEED_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
const MAX_FEED_BYTES: usize = if cfg!(test) { 64 << 10 } else { 64 << 20 };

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
    /// Doesn't follow redirects: feed fetches follow them by hand to see permanent moves.
    manual: reqwest::Client,
    /// For downloads: no read timeout of reqwest's, which counts from the last chunk even
    /// while nobody reads (a paced download, D27); `download::fetch` times reads itself.
    downloads: reqwest::Client,
}

impl Http {
    /// Builds a client that sends `user_agent` on every request.
    ///
    /// # Errors
    /// Returns [`NetError`] if the TLS backend can't be initialised.
    pub fn new(user_agent: &str) -> Result<Self, NetError> {
        // No overall timeout here (downloads run long), but a stalled connection fails.
        let client = reqwest::Client::builder()
            .user_agent(user_agent)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()?;
        let manual = reqwest::Client::builder()
            .user_agent(user_agent)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FEED_TIMEOUT)
            .build()?;
        let downloads = reqwest::Client::builder()
            .user_agent(user_agent)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()?;
        Ok(Self {
            client,
            manual,
            downloads,
        })
    }

    /// Sends a GET to `url` and returns the HTTP status code.
    ///
    /// # Errors
    /// Returns [`NetError`] on connection, TLS or protocol failure. HTTP error statuses
    /// are returned as codes, not errors.
    pub async fn status(&self, url: &str) -> Result<u16, NetError> {
        Ok(self.client.get(url).send().await?.status().as_u16())
    }

    /// A GET for a download (04): the whole file, or from byte `offset` with `If-Range`
    /// `validator` when resuming, so a changed file comes back whole (200) instead of
    /// spliced (L1). Redirects are followed; only 200 and 206 are accepted.
    ///
    /// # Errors
    /// [`NetError`] on network failure or any other status.
    pub async fn get_download(
        &self,
        url: &str,
        resume: Option<(u64, &str)>,
    ) -> Result<reqwest::Response, NetError> {
        let mut request = self.downloads.get(url);
        if let Some((offset, validator)) = resume {
            request = request
                .header(reqwest::header::RANGE, format!("bytes={offset}-"))
                .header(reqwest::header::IF_RANGE, validator);
        }
        let response = tokio::time::timeout(READ_TIMEOUT, request.send())
            .await
            .map_err(|_| NetError::Stalled)??;
        match response.status().as_u16() {
            200 | 206 => Ok(response),
            code => Err(NetError::Status(code)),
        }
    }

    /// A conditional GET of `url` with `validators`, for feeds: 20 s at most for each
    /// request, bodies up to 64 MB. `moved_to` is where the URL now permanently lives (an
    /// unbroken chain of 301/308 from the start), if it moved.
    ///
    /// # Errors
    /// [`NetError`] on network failure, an error status or a redirect loop.
    pub async fn get_conditional(
        &self,
        url: &str,
        validators: &Validators,
    ) -> Result<Fetched, NetError> {
        let mut current = reqwest::Url::parse(url).map_err(|_| NetError::BadUrl(url.to_owned()))?;
        let mut moved_to = None;
        let mut permanent = true;
        for _ in 0..=MAX_REDIRECTS {
            let mut request = self.manual.get(current.clone());
            if let Some(etag) = &validators.etag {
                request = request.header(reqwest::header::IF_NONE_MATCH, etag);
            }
            if let Some(date) = &validators.last_modified {
                request = request.header(reqwest::header::IF_MODIFIED_SINCE, date);
            }
            let response = request.send().await?;
            let status = response.status();
            if status.is_redirection() && status != reqwest::StatusCode::NOT_MODIFIED {
                let next = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|l| l.to_str().ok())
                    .and_then(|l| current.join(l).ok())
                    .ok_or(NetError::Status(status.as_u16()))?;
                permanent &= matches!(status.as_u16(), 301 | 308);
                if permanent {
                    moved_to = Some(next.to_string());
                }
                current = next;
                continue;
            }
            let header = |name| {
                response
                    .headers()
                    .get(name)
                    .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
                    .map(ToOwned::to_owned)
            };
            let validators = Validators {
                etag: header(reqwest::header::ETAG),
                last_modified: header(reqwest::header::LAST_MODIFIED),
            };
            if status == reqwest::StatusCode::NOT_MODIFIED {
                return Ok(Fetched::NotModified {
                    validators,
                    moved_to,
                });
            }
            if !status.is_success() {
                return Err(NetError::Status(status.as_u16()));
            }
            if response
                .content_length()
                .is_some_and(|n| n > MAX_FEED_BYTES as u64)
            {
                return Err(NetError::TooLarge);
            }
            let mut response = response;
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if body.len() + chunk.len() > MAX_FEED_BYTES {
                    return Err(NetError::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            return Ok(Fetched::Body {
                body,
                validators,
                moved_to,
                url: current.to_string(),
            });
        }
        Err(NetError::Redirects)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_http::{response, serve_seq};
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
    async fn conditional_get_returns_body_and_validators() {
        let (url, server) = serve_seq(vec![response(
            "200 OK",
            "ETag: \"v1\"\r\nLast-Modified: Tue, 02 Jan 2024 10:00:00 GMT\r\n",
            "<rss/>",
        )])
        .await;
        let got = Http::new("t")
            .unwrap()
            .get_conditional(&format!("{url}/feed"), &Validators::default())
            .await
            .unwrap();
        assert_eq!(
            got,
            Fetched::Body {
                body: b"<rss/>".to_vec(),
                validators: Validators {
                    etag: Some("\"v1\"".into()),
                    last_modified: Some("Tue, 02 Jan 2024 10:00:00 GMT".into()),
                },
                moved_to: None,
                url: format!("{url}/feed"),
            }
        );
        let heads = server.await.unwrap();
        assert!(!heads[0].contains("if-none-match"), "{}", heads[0]);
    }

    #[tokio::test]
    async fn sends_validators_and_reports_not_modified() {
        let (url, server) = serve_seq(vec![response("304 Not Modified", "", "")]).await;
        let validators = Validators {
            etag: Some("\"v1\"".into()),
            last_modified: Some("Tue, 02 Jan 2024 10:00:00 GMT".into()),
        };
        let got = Http::new("t")
            .unwrap()
            .get_conditional(&url, &validators)
            .await
            .unwrap();
        assert_eq!(
            got,
            Fetched::NotModified {
                validators: Validators::default(),
                moved_to: None
            }
        );
        let head = &server.await.unwrap()[0];
        assert!(head.contains("if-none-match: \"v1\""), "{head}");
        assert!(
            head.contains("if-modified-since: tue, 02 jan 2024 10:00:00 gmt"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn only_an_unbroken_chain_of_permanent_redirects_is_a_move() {
        // 301 → 308 → 302 → 200: moved to where the 308 pointed, not past the 302.
        let (url, server) = serve_seq(vec![
            response("301 Moved Permanently", "Location: /b\r\n", ""),
            response("308 Permanent Redirect", "Location: /c\r\n", ""),
            response("302 Found", "Location: /d\r\n", ""),
            response("304 Not Modified", "", ""),
        ])
        .await;
        let got = Http::new("t")
            .unwrap()
            .get_conditional(&format!("{url}/a"), &Validators::default())
            .await
            .unwrap();
        assert_eq!(
            got,
            Fetched::NotModified {
                validators: Validators::default(),
                moved_to: Some(format!("{url}/c"))
            }
        );
        let heads = server.await.unwrap();
        assert!(heads[3].starts_with("get /d "), "{}", heads[3]);
    }

    #[tokio::test]
    async fn errors_statuses_loops_and_bad_urls() {
        let http = Http::new("t").unwrap();
        let (url, _s) = serve_seq(vec![response("404 Not Found", "", "")]).await;
        assert!(matches!(
            http.get_conditional(&url, &Validators::default()).await,
            Err(NetError::Status(404))
        ));
        let (url, _s) = serve_seq(vec![response("301 Moved Permanently", "", "")]).await;
        assert!(
            matches!(
                http.get_conditional(&url, &Validators::default()).await,
                Err(NetError::Status(301))
            ),
            "a redirect without Location"
        );
        let looping = vec![response("302 Found", "Location: /\r\n", ""); MAX_REDIRECTS + 1];
        let (url, _s) = serve_seq(looping).await;
        assert!(matches!(
            http.get_conditional(&url, &Validators::default()).await,
            Err(NetError::Redirects)
        ));
        let (url, _s) = serve_seq(vec![format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_FEED_BYTES + 1
        )])
        .await;
        assert!(
            matches!(
                http.get_conditional(&url, &Validators::default()).await,
                Err(NetError::TooLarge)
            ),
            "refused by its length before reading"
        );
        // Without a length: stopped while reading.
        let big = "x".repeat(MAX_FEED_BYTES + 1);
        let (url, _s) = serve_seq(vec![format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{big}"
        )])
        .await;
        assert!(matches!(
            http.get_conditional(&url, &Validators::default()).await,
            Err(NetError::TooLarge)
        ));
        let err = http
            .get_conditional("not a url", &Validators::default())
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "not a web address: not a url");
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
