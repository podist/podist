// SPDX-License-Identifier: GPL-3.0-or-later
//! Fetching an episode into its `.part` file (04, D23). The downloader is the file's only
//! writer and fills it in order from byte 0. A resume asks for the rest with `Range` and
//! `If-Range`; anything but the exact continuation of the same file (a `200`, another start
//! byte, another total length) restarts from 0. Responses are never spliced (L1).

use std::path::Path;

use tokio::io::AsyncWriteExt;

use crate::net::{Http, NetError};

/// What a resume needs to know about a partial file: the validator and total length of the
/// response that started it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartInfo {
    /// A strong `ETag`, else `Last-Modified`; without one a partial file can't be resumed.
    pub validator: Option<String>,
    pub total: Option<u64>,
}

/// Why a fetch failed. The message is safe to show to the user.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error(transparent)]
    Net(#[from] NetError),
    #[error("can't write the download: {0}")]
    Io(#[from] std::io::Error),
    /// The connection ended before the whole file arrived.
    #[error("download ended early ({got} of {want} bytes)")]
    Short { got: u64, want: u64 },
    /// The server keeps answering with a part of the file nobody asked for.
    #[error("the server sent the wrong part of the file")]
    BadRange,
    /// The resume info couldn't be stored, so nothing was written (a resume after a crash
    /// could otherwise be checked against the wrong response).
    #[error("can't record the download: {0}")]
    Record(String),
    /// The server answered with a web page, not the episode's file (a wrong link).
    #[error("the episode link leads to a web page, not audio")]
    NotAudio,
    /// Stopped while paused ahead of playback on mobile data, with no reader left (D27).
    #[error("stopped ahead of playback on mobile data")]
    Paused,
}

/// What a paced download does after a chunk (D27).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    Go,
    /// Stop reading for a while: the connection stays open, nothing more is asked of the
    /// server (asking again could get a different file, D55).
    Wait,
    /// End here, the file kept for a resume.
    Stop,
}

/// How often a waiting download asks again.
const PACE_CHECK: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(10)
} else {
    std::time::Duration::from_millis(250)
};

/// Fetches `url` into `part`, resuming what's there if `known` allows it. `on_start` gets
/// the new [`PartInfo`] whenever a response starts the file from byte 0, and must store it
/// before any byte is written (an error stops the fetch there). `on_progress` gets the
/// file's length whenever more of it is on disk, readable by a streaming reader (D23).
/// `pace` is asked after each chunk (D27): wait, or stop with [`DownloadError::Paused`].
/// Returns the file's length; the file is flushed to disk.
///
/// # Errors
/// [`DownloadError`] on network failure, an early end, a write failure, a server that
/// keeps sending the wrong range, or `on_start` failing. What was written stays, for a
/// resume.
pub async fn fetch(
    http: &Http,
    url: &str,
    part: &Path,
    known: &PartInfo,
    mut on_start: impl FnMut(&PartInfo) -> Result<(), DownloadError>,
    mut on_progress: impl FnMut(u64),
    mut pace: impl FnMut(u64) -> Pace,
) -> Result<u64, DownloadError> {
    let mut known = known.clone();
    let mut restarted = false;
    loop {
        let have = tokio::fs::metadata(part).await.map_or(0, |m| m.len());
        // Every byte is already here (e.g. a crash before the rename): a range request
        // would only get a 416.
        if have > 0 && known.validator.is_some() && known.total == Some(have) {
            on_progress(have);
            return Ok(have);
        }
        let resume = match (&known.validator, have) {
            (Some(v), 1..) => Some((have, v.as_str())),
            _ => None,
        };
        let mut response = http.get_download(url, resume).await?;
        // Episode files are never web pages: nothing is written from one.
        if is_html(&response) {
            return Err(DownloadError::NotAudio);
        }
        let (append, total) = if response.status().as_u16() == 206 {
            match content_range(&response) {
                // The continuation of the same file: same start, same total length.
                Some((start, total))
                    if resume.is_some()
                        && start == have
                        && (known.total.is_none() || total == known.total)
                        // A server that ignores If-Range may send another file's bytes:
                        // only one that says it's the same file is appended (L1, D59).
                        && continues(&response, known.validator.as_deref()) =>
                {
                    (true, total)
                }
                // A plain request answered from byte 0 with a 206: the file starts here.
                Some((0, total)) if resume.is_none() => {
                    let info = PartInfo {
                        validator: validator(&response),
                        total,
                    };
                    on_start(&info)?;
                    (false, info.total)
                }
                // Not what we asked for: start over once without resuming.
                _ if !restarted => {
                    restarted = true;
                    known = PartInfo::default();
                    // Readers learn the bytes are going before they go.
                    on_progress(0);
                    tokio::fs::write(part, b"").await?;
                    continue;
                }
                _ => return Err(DownloadError::BadRange),
            }
        } else {
            let info = PartInfo {
                validator: validator(&response),
                total: response.content_length(),
            };
            on_start(&info)?;
            (false, info.total)
        };
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(part)
            .await?;
        let mut written = if append { have } else { 0 };
        on_progress(written);
        let body = async {
            // Timed per read: a paced wait between reads isn't a stall.
            while let Some(chunk) = tokio::time::timeout(crate::net::READ_TIMEOUT, response.chunk())
                .await
                .map_err(|_| NetError::Stalled)?
                .map_err(NetError::from)?
            {
                file.write_all(&chunk).await?;
                // On disk before anyone is told it's there.
                file.flush().await?;
                written += chunk.len() as u64;
                on_progress(written);
                loop {
                    match pace(written) {
                        Pace::Go => break,
                        Pace::Wait => tokio::time::sleep(PACE_CHECK).await,
                        Pace::Stop => return Err(DownloadError::Paused),
                    }
                }
            }
            Ok::<_, DownloadError>(())
        }
        .await;
        // Also after a failed body: tokio finishes writes in the background, and the next
        // attempt must see every byte that arrived before it measures the file to resume.
        file.flush().await?;
        file.sync_all().await?;
        body?;
        if let Some(want) = total
            && written != want
        {
            return Err(DownloadError::Short { got: written, want });
        }
        return Ok(written);
    }
}

/// Whether the response is a web page (`text/html` or XHTML, any parameters).
fn is_html(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| {
            t.split(';').next().is_some_and(|m| {
                let m = m.trim();
                m.eq_ignore_ascii_case("text/html")
                    || m.eq_ignore_ascii_case("application/xhtml+xml")
            })
        })
}

/// `Content-Range: bytes <start>-<end>/<total>` → (start, total; `None` for `*`).
fn content_range(response: &reqwest::Response) -> Option<(u64, Option<u64>)> {
    let value = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)?
        .to_str()
        .ok()?;
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let start = range.split_once('-')?.0.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    Some((start, total))
}

/// The response's validator for `If-Range`: a strong `ETag` (weak ones can't be used
/// there), else `Last-Modified`.
fn validator(response: &reqwest::Response) -> Option<String> {
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
    };
    header(reqwest::header::ETAG)
        .filter(|e| !e.starts_with("W/"))
        .or_else(|| header(reqwest::header::LAST_MODIFIED))
        .map(ToOwned::to_owned)
}

/// Whether a 206 says it's the file `stored` validated (D59): the same strong `ETag`, or
/// the same `Last-Modified` if that's what was stored. Without that, a continuation could be
/// another file of the same length.
fn continues(response: &reqwest::Response, stored: Option<&str>) -> bool {
    let Some(stored) = stored else {
        return false;
    };
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
    };
    // A stored ETag is always a strong one, quoted (`validator`).
    let name = if stored.starts_with('"') {
        reqwest::header::ETAG
    } else {
        reqwest::header::LAST_MODIFIED
    };
    header(name) == Some(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_http::{response, serve_seq};

    fn part_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("podist-dl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        let _ = std::fs::remove_file(&p);
        p
    }

    fn http() -> Http {
        Http::new("t").unwrap()
    }

    /// [`fetch`] without progress reports.
    async fn fetch_t(
        http: &Http,
        url: &str,
        part: &Path,
        known: &PartInfo,
        on_start: impl FnMut(&PartInfo) -> Result<(), DownloadError>,
    ) -> Result<u64, DownloadError> {
        fetch(http, url, part, known, on_start, |_| {}, |_| Pace::Go).await
    }

    #[tokio::test]
    async fn a_whole_file_records_how_to_resume() {
        let (url, server) =
            serve_seq(vec![response("200 OK", "ETag: \"e1\"\r\n", "hello world")]).await;
        let part = part_path("whole.part");
        let mut started = Vec::new();
        let n = fetch_t(&http(), &url, &part, &PartInfo::default(), |i| {
            started.push(i.clone());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(n, 11);
        assert_eq!(std::fs::read(&part).unwrap(), b"hello world");
        assert_eq!(
            started,
            [PartInfo {
                validator: Some("\"e1\"".into()),
                total: Some(11)
            }]
        );
        let head = &server.await.unwrap()[0];
        assert!(!head.contains("range:"), "{head}");
    }

    #[tokio::test]
    async fn a_resume_appends_the_continuation() {
        let (url, server) = serve_seq(vec![response(
            "206 Partial Content",
            "ETag: \"e1\"\r\nContent-Range: bytes 5-10/11\r\n",
            " world",
        )])
        .await;
        let part = part_path("resume.part");
        std::fs::write(&part, b"hello").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: Some(11),
        };
        let n = fetch_t(
            &http(),
            &url,
            &part,
            &known,
            |_| -> Result<(), DownloadError> { panic!("not restarted") },
        )
        .await
        .unwrap();
        assert_eq!(n, 11);
        assert_eq!(std::fs::read(&part).unwrap(), b"hello world");
        let head = &server.await.unwrap()[0];
        assert!(head.contains("range: bytes=5-"), "{head}");
        assert!(head.contains("if-range: \"e1\""), "{head}");
    }

    #[tokio::test]
    async fn a_changed_file_restarts_instead_of_splicing() {
        // Dynamic ads: the server answers 200 with a different file.
        let (url, _s) = serve_seq(vec![response(
            "200 OK",
            "ETag: \"e2\"\r\n",
            "NEW AUDIO FILE",
        )])
        .await;
        let part = part_path("changed.part");
        std::fs::write(&part, b"hello").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: Some(11),
        };
        let mut started = Vec::new();
        fetch_t(&http(), &url, &part, &known, |i| {
            started.push(i.clone());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), b"NEW AUDIO FILE");
        assert_eq!(started[0].validator.as_deref(), Some("\"e2\""));
    }

    #[tokio::test]
    async fn a_206_that_does_not_continue_the_file_restarts() {
        // Wrong start, then a changed total: each time the file starts over from 0.
        let (url, server) = serve_seq(vec![
            response(
                "206 Partial Content",
                "Content-Range: bytes 0-10/11\r\n",
                "hello world",
            ),
            response("200 OK", "ETag: \"e1\"\r\n", "hello world"),
        ])
        .await;
        let part = part_path("wrong-start.part");
        std::fs::write(&part, b"hello").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: Some(11),
        };
        fetch_t(&http(), &url, &part, &known, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), b"hello world");
        let heads = server.await.unwrap();
        assert!(
            !heads[1].contains("range:"),
            "restarted without a range: {}",
            heads[1]
        );

        let (url, _s) = serve_seq(vec![
            response(
                "206 Partial Content",
                "Content-Range: bytes 5-12/13\r\n",
                " world!!",
            ),
            response("200 OK", "", "fresh"),
        ])
        .await;
        std::fs::write(&part, b"hello").unwrap();
        fetch_t(&http(), &url, &part, &known, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(&part).unwrap(),
            b"fresh",
            "total changed 11 → 13"
        );
    }

    #[tokio::test]
    async fn a_continuation_of_another_file_is_not_appended() {
        // Same length, but the 206 says it's another file: start over, never splice.
        let (url, _s) = serve_seq(vec![
            response(
                "206 Partial Content",
                "ETag: \"e2\"\r\nContent-Range: bytes 5-10/11\r\n",
                " WORLD",
            ),
            response("200 OK", "ETag: \"e2\"\r\n", "HELLO WORLD"),
        ])
        .await;
        let part = part_path("other.part");
        std::fs::write(&part, b"hello").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: Some(11),
        };
        fetch_t(&http(), &url, &part, &known, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), b"HELLO WORLD");
    }

    #[tokio::test]
    async fn a_continuation_needs_the_same_validator_of_the_same_kind() {
        // (stored, the 206's headers, appended?)
        let lm = "Tue, 01 Dec 2026 10:00:00 GMT";
        let cases = [
            ("\"e1\"".to_string(), String::new(), false),
            (
                "\"e1\"".to_string(),
                "ETag: W/\"e1\"\r\n".to_string(),
                false,
            ),
            (
                "\"e1\"".to_string(),
                format!("Last-Modified: {lm}\r\n"),
                false,
            ),
            (lm.to_string(), format!("Last-Modified: {lm}\r\n"), true),
            (lm.to_string(), "ETag: \"e1\"\r\n".to_string(), false),
        ];
        for (i, (stored, headers, appended)) in cases.into_iter().enumerate() {
            let (url, server) = serve_seq(vec![
                response(
                    "206 Partial Content",
                    &format!("{headers}Content-Range: bytes 5-10/11\r\n"),
                    " WORLD",
                ),
                response("200 OK", "ETag: \"e2\"\r\n", "HELLO WORLD"),
            ])
            .await;
            let part = part_path(&format!("kind{i}.part"));
            std::fs::write(&part, b"hello").unwrap();
            let known = PartInfo {
                validator: Some(stored),
                total: Some(11),
            };
            fetch_t(&http(), &url, &part, &known, |_| Ok(()))
                .await
                .unwrap();
            let want: &[u8] = if appended {
                b"hello WORLD"
            } else {
                b"HELLO WORLD"
            };
            assert_eq!(std::fs::read(&part).unwrap(), want, "case {i}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn no_validator_means_no_resume() {
        let (url, server) = serve_seq(vec![response("200 OK", "", "hello world")]).await;
        let part = part_path("novalidator.part");
        std::fs::write(&part, b"hello").unwrap();
        let mut started = Vec::new();
        fetch_t(&http(), &url, &part, &PartInfo::default(), |i| {
            started.push(i.clone());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), b"hello world");
        assert_eq!(started[0].validator, None);
        assert!(!server.await.unwrap()[0].contains("range:"));
    }

    #[tokio::test]
    async fn a_web_page_is_not_an_episode() {
        let (url, _s) = serve_seq(vec![response(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            "<!DOCTYPE html><html></html>",
        )])
        .await;
        let part = part_path("page.part");
        let err = fetch_t(&http(), &url, &part, &PartInfo::default(), |_| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, DownloadError::NotAudio), "{err}");
        assert!(!part.exists(), "nothing written");
        // XHTML too.
        let (url, _s) = serve_seq(vec![response(
            "200 OK",
            "Content-Type: application/xhtml+xml\r\n",
            "<html/>",
        )])
        .await;
        let err = fetch_t(&http(), &url, &part, &PartInfo::default(), |_| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, DownloadError::NotAudio), "{err}");
    }

    #[tokio::test]
    async fn an_early_end_keeps_what_arrived() {
        // Claims 11 bytes, sends 5 and closes.
        let (url, _s) = serve_seq(vec![
            "HTTP/1.1 200 OK\r\nETag: \"e1\"\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello".to_owned(),
        ])
        .await;
        let part = part_path("short.part");
        let err = fetch_t(&http(), &url, &part, &PartInfo::default(), |_| Ok(()))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                DownloadError::Short { got: 5, want: 11 } | DownloadError::Net(_)
            ),
            "{err:?}"
        );
        assert_eq!(std::fs::read(&part).unwrap(), b"hello");
    }

    #[tokio::test]
    async fn a_body_shorter_than_its_total_is_an_early_end() {
        // A well-formed 206 for bytes 5-10, but the file is said to be 20 bytes long.
        let (url, _s) = serve_seq(vec![response(
            "206 Partial Content",
            "ETag: \"e1\"\r\nContent-Range: bytes 5-10/20\r\n",
            " world",
        )])
        .await;
        let part = part_path("short-total.part");
        std::fs::write(&part, b"hello").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: Some(20),
        };
        let err = fetch_t(&http(), &url, &part, &known, |_| Ok(()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, DownloadError::Short { got: 11, want: 20 }),
            "{err:?}"
        );
        assert_eq!(err.to_string(), "download ended early (11 of 20 bytes)");
    }

    #[tokio::test]
    async fn progress_follows_the_file_on_disk() {
        let (url, _s) = serve_seq(vec![response(
            "206 Partial Content",
            "ETag: \"e1\"\r\nContent-Range: bytes 5-10/11\r\n",
            " world",
        )])
        .await;
        let part = part_path("progress.part");
        std::fs::write(&part, b"hello").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: Some(11),
        };
        let mut seen = Vec::new();
        fetch(
            &http(),
            &url,
            &part,
            &known,
            |_| Ok(()),
            |n| {
                // Each reported length is readable now.
                assert!(std::fs::metadata(&part).unwrap().len() >= n);
                seen.push(n);
            },
            |_| Pace::Go,
        )
        .await
        .unwrap();
        assert_eq!(seen.first(), Some(&5), "what's there already");
        assert_eq!(seen.last(), Some(&11));
    }

    #[tokio::test]
    async fn a_paced_fetch_waits_and_stops() {
        let body = "x".repeat(300_000);
        let (url, server) = serve_seq(vec![
            response("200 OK", "ETag: \"e1\"\r\n", &body),
            response("200 OK", "ETag: \"e1\"\r\n", &body),
        ])
        .await;
        // Waits a few times along the way, on the same connection.
        let part = part_path("pace.part");
        let mut waits = 0;
        let whole = fetch(
            &http(),
            &url,
            &part,
            &PartInfo::default(),
            |_| Ok(()),
            |_| {},
            |_| {
                waits += 1;
                if waits % 3 == 0 { Pace::Go } else { Pace::Wait }
            },
        )
        .await;
        assert_eq!(whole.unwrap(), 300_000);
        assert!(waits > 2);
        let part = part_path("stop.part");
        let stopped = fetch(
            &http(),
            &url,
            &part,
            &PartInfo::default(),
            |_| Ok(()),
            |_| {},
            |_| Pace::Stop,
        )
        .await;
        assert!(matches!(stopped, Err(DownloadError::Paused)));
        assert!(std::fs::metadata(&part).unwrap().len() < 300_000);
        assert_eq!(server.await.unwrap().len(), 2, "one request each");
    }

    #[tokio::test]
    async fn a_complete_part_needs_no_request() {
        let part = part_path("complete.part");
        std::fs::write(&part, b"hello world").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: Some(11),
        };
        // No server: any request would fail.
        let n = fetch_t(&http(), "http://127.0.0.1:0/", &part, &known, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(n, 11);
    }

    #[tokio::test]
    async fn a_206_from_byte_0_starts_the_file_and_records_it() {
        let (url, _s) = serve_seq(vec![response(
            "206 Partial Content",
            "ETag: \"e9\"\r\nContent-Range: bytes 0-4/5\r\n",
            "hello",
        )])
        .await;
        let part = part_path("206-start.part");
        let mut started = Vec::new();
        fetch_t(&http(), &url, &part, &PartInfo::default(), |i| {
            started.push(i.clone());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            started,
            [PartInfo {
                validator: Some("\"e9\"".into()),
                total: Some(5)
            }]
        );
    }

    #[tokio::test]
    async fn a_server_that_keeps_sending_the_wrong_range_fails() {
        let wrong = response(
            "206 Partial Content",
            "Content-Range: bytes 3-4/5\r\n",
            "lo",
        );
        let (url, _s) = serve_seq(vec![wrong.clone(), wrong]).await;
        let part = part_path("wrong-range.part");
        let err = fetch_t(&http(), &url, &part, &PartInfo::default(), |_| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, DownloadError::BadRange), "{err:?}");
    }

    #[tokio::test]
    async fn a_failed_record_writes_nothing() {
        let (url, _s) = serve_seq(vec![response("200 OK", "ETag: \"e2\"\r\n", "NEW")]).await;
        let part = part_path("record.part");
        std::fs::write(&part, b"old").unwrap();
        let err = fetch_t(&http(), &url, &part, &PartInfo::default(), |_| {
            Err(DownloadError::Record("db locked".into()))
        })
        .await
        .unwrap_err();
        assert!(matches!(err, DownloadError::Record(_)), "{err:?}");
        assert_eq!(std::fs::read(&part).unwrap(), b"old");
    }

    #[tokio::test]
    async fn weak_etags_fall_back_to_last_modified() {
        let (url, _s) = serve_seq(vec![
            response(
                "200 OK",
                "ETag: W/\"weak\"\r\nLast-Modified: Tue, 02 Jan 2024 10:00:00 GMT\r\n",
                "x",
            ),
            response("200 OK", "ETag: W/\"weak\"\r\n", "x"),
        ])
        .await;
        let part = part_path("weak.part");
        let mut started = Vec::new();
        fetch_t(&http(), &url, &part, &PartInfo::default(), |i| {
            started.push(i.clone());
            Ok(())
        })
        .await
        .unwrap();
        fetch_t(&http(), &url, &part, &PartInfo::default(), |i| {
            started.push(i.clone());
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            started[0].validator.as_deref(),
            Some("Tue, 02 Jan 2024 10:00:00 GMT")
        );
        assert_eq!(started[1].validator, None);
    }

    #[tokio::test]
    async fn error_statuses_and_unknown_totals() {
        let (url, _s) = serve_seq(vec![
            response("404 Not Found", "", ""),
            response(
                "206 Partial Content",
                "ETag: \"e1\"\r\nContent-Range: bytes 5-10/*\r\n",
                " world",
            ),
        ])
        .await;
        let part = part_path("status.part");
        let err = fetch_t(&http(), &url, &part, &PartInfo::default(), |_| Ok(()))
            .await
            .unwrap_err();
        assert!(
            matches!(err, DownloadError::Net(NetError::Status(404))),
            "{err:?}"
        );
        std::fs::write(&part, b"hello").unwrap();
        let known = PartInfo {
            validator: Some("\"e1\"".into()),
            total: None,
        };
        let n = fetch_t(&http(), &url, &part, &known, |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(n, 11, "an unknown total is accepted at the end of the body");
    }
}
