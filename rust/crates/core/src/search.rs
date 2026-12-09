// SPDX-License-Identifier: GPL-3.0-or-later
//! Podcast search (03, R7). The keyless Podcast Index endpoint for now: it answers in the
//! iTunes Search format without an API key (D9). The keyed `/search/byterm` comes with a
//! registered read-only key. No requests go to Apple. Results are cached for 24 h.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::net::{Fetched, Http, NetError, Validators};

/// The keyless search endpoint.
pub const KEYLESS_URL: &str = "https://api.podcastindex.org/search";

const CACHE_FOR: Duration = Duration::from_hours(24);

/// A podcast found by search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub title: String,
    pub author: Option<String>,
    pub feed_url: String,
    pub artwork_url: Option<String>,
    pub episode_count: Option<u32>,
}

/// Why a search failed. The message is safe to show to the user.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error(transparent)]
    Net(#[from] NetError),
    #[error("search answered with something unreadable: {0}")]
    Unreadable(String),
}

#[derive(serde::Deserialize)]
struct Response {
    #[serde(default)]
    results: Vec<Item>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    collection_name: Option<String>,
    artist_name: Option<String>,
    feed_url: Option<String>,
    artwork_url600: Option<String>,
    track_count: Option<u32>,
}

/// Searches podcasts by name.
#[derive(Debug)]
pub struct Search {
    http: Http,
    url: String,
    cache: Mutex<HashMap<String, (Instant, Vec<SearchResult>)>>,
}

impl Search {
    /// Searches at `url` (normally [`KEYLESS_URL`]).
    #[must_use]
    pub fn new(http: Http, url: &str) -> Self {
        Self {
            http,
            url: url.to_owned(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Podcasts matching `term`, best first; none for a blank term (without asking).
    ///
    /// # Errors
    /// [`SearchError`] if the search can't be reached or answers with something else.
    pub async fn search(&self, term: &str) -> Result<Vec<SearchResult>, SearchError> {
        let term = term.trim();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        let key = term.to_lowercase();
        if let Some(results) = self.cached(&key) {
            return Ok(results);
        }
        let url = reqwest::Url::parse_with_params(&self.url, &[("term", term)])
            .map_err(|_| NetError::BadUrl(self.url.clone()))?;
        let Fetched::Body { body, .. } = self
            .http
            .get_conditional(url.as_str(), &Validators::default())
            .await?
        else {
            return Err(NetError::Status(304).into());
        };
        let results = parse(&body)?;
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|_, (at, _)| at.elapsed() < CACHE_FOR);
        cache.insert(key, (Instant::now(), results.clone()));
        Ok(results)
    }

    fn cached(&self, key: &str) -> Option<Vec<SearchResult>> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache
            .get(key)
            .filter(|(at, _)| at.elapsed() < CACHE_FOR)
            .map(|(_, results)| results.clone())
    }
}

/// The results with a feed URL, each feed once, in the order given.
fn parse(body: &[u8]) -> Result<Vec<SearchResult>, SearchError> {
    let response: Response =
        serde_json::from_slice(body).map_err(|e| SearchError::Unreadable(e.to_string()))?;
    let mut seen = std::collections::HashSet::new();
    Ok(response
        .results
        .into_iter()
        .filter_map(|item| {
            let feed_url = item.feed_url.filter(|u| !u.trim().is_empty())?;
            let text = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
            seen.insert(feed_url.clone()).then(|| SearchResult {
                title: text(item.collection_name).unwrap_or_else(|| feed_url.clone()),
                author: text(item.artist_name),
                feed_url,
                artwork_url: item.artwork_url600,
                episode_count: item.track_count,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_http::{response, serve_seq};

    const BODY: &str = r#"{"resultCount":4,"results":[
        {"collectionName":"Serial","artistName":"Serial Productions","feedUrl":"https://feeds.simplecast.com/xl36XBC2","artworkUrl600":"https://img/serial.jpg","trackCount":129},
        {"collectionName":"No feed","artistName":"x"},
        {"collectionName":"Serial again","feedUrl":"https://feeds.simplecast.com/xl36XBC2"},
        {"feedUrl":"https://e/untitled.xml","collectionName":" ","artistName":""}
    ]}"#;

    #[tokio::test]
    async fn searches_parses_and_caches() {
        let (url, server) = serve_seq(vec![response("200 OK", "", BODY)]).await;
        let search = Search::new(Http::new("t").unwrap(), &format!("{url}/search"));
        let results = search.search("  Serial Show ").await.unwrap();
        assert_eq!(
            results[0],
            SearchResult {
                title: "Serial".into(),
                author: Some("Serial Productions".into()),
                feed_url: "https://feeds.simplecast.com/xl36XBC2".into(),
                artwork_url: Some("https://img/serial.jpg".into()),
                episode_count: Some(129),
            }
        );
        assert_eq!(
            results.len(),
            2,
            "no feed URL and a repeated feed are left out"
        );
        assert_eq!(results[1].title, "https://e/untitled.xml");
        assert_eq!(results[1].author, None, "blank texts are no texts");
        // Same term, any case: from the cache, no second request.
        assert_eq!(search.search("serial show").await.unwrap(), results);
        let heads = server.await.unwrap();
        assert_eq!(heads.len(), 1);
        assert!(
            heads[0].starts_with("get /search?term=serial+show "),
            "{}",
            heads[0]
        );
    }

    #[tokio::test]
    async fn blank_terms_and_bad_answers() {
        let (url, _s) = serve_seq(vec![
            response("200 OK", "", "<html>not json</html>"),
            response("500 Internal Server Error", "", ""),
            response("304 Not Modified", "", ""),
        ])
        .await;
        let search = Search::new(Http::new("t").unwrap(), &url);
        assert_eq!(search.search("   ").await.unwrap(), []);
        let err = search.search("a").await.unwrap_err();
        assert!(
            err.to_string()
                .starts_with("search answered with something unreadable"),
            "{err}"
        );
        assert!(matches!(
            search.search("b").await,
            Err(SearchError::Net(NetError::Status(500)))
        ));
        assert!(matches!(
            search.search("c").await,
            Err(SearchError::Net(NetError::Status(304)))
        ));
        let bad = Search::new(Http::new("t").unwrap(), "not a url");
        assert!(matches!(
            bad.search("x").await,
            Err(SearchError::Net(NetError::BadUrl(_)))
        ));
    }

    #[test]
    fn missing_results_mean_none() {
        assert_eq!(parse(b"{}").unwrap(), []);
    }
}
