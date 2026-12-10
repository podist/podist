// SPDX-License-Identifier: GPL-3.0-or-later
//! `import`: subscribe to a feed in a library on disk and list what it holds (03).

use std::path::Path;

use podist_core::db::Db;
use podist_core::library::{Library, Refreshed};
use podist_core::net::Http;

/// Subscribes to `url` in the library at `dir` (refreshing it if already there) and prints
/// the podcast and its newest episodes.
///
/// # Errors
/// A message for the user.
pub fn run(url: &str, dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let db = Db::open(dir).map_err(|e| e.to_string())?;
    let http =
        Http::new(&format!("podist-cli/{}", podist_core::version())).map_err(|e| e.to_string())?;
    let library = Library::new(db, http, dir.join("downloads"), dir.join("artwork"));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let known = library.podcasts().map_err(|e| e.to_string())?;
        let id = library.subscribe(url).await.map_err(|e| e.to_string())?;
        if known.iter().any(|p| p.id == id) {
            match library.refresh(id).await.map_err(|e| e.to_string())? {
                Refreshed::NotModified => println!("already subscribed; feed unchanged"),
                Refreshed::Updated { new_episodes } => {
                    println!("already subscribed; {new_episodes} new episodes");
                }
            }
        }
        Ok::<_, String>(())
    })?;
    let podcasts = library.podcasts().map_err(|e| e.to_string())?;
    for p in &podcasts {
        let episodes = library.episodes(p.id).map_err(|e| e.to_string())?;
        println!("{} <{}>: {} episodes", p.title, p.feed_url, episodes.len());
        for e in episodes.iter().take(3) {
            println!("  {}", e.title);
        }
    }
    Ok(())
}
