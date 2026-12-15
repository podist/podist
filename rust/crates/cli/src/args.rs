// SPDX-License-Identifier: GPL-3.0-or-later
//! Command-line parsing. Small enough not to need a parser crate yet.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Prints the version.
    Version,
    /// Plays files in order, gaplessly (M1).
    Play { files: Vec<PathBuf>, speed: f32 },
    /// Subscribes to a feed (refreshing it if already subscribed) in the library at `db`.
    Import { url: String, db: PathBuf },
    /// Prints a file's silences and where skips land (10: smart-skip tuning).
    Silences { file: PathBuf },
}

/// Where the CLI keeps its library unless `--db` says otherwise.
pub const DEFAULT_DB: &str = "podist-data";

pub const USAGE: &str = "\
usage: podist-cli                               print the version
       podist-cli play <file>... [--speed X]    play files in order (0.5-3.0x)
       podist-cli import <feed-url> [--db DIR]  subscribe (library in DIR, default podist-data)
       podist-cli silences <file>               silences found and where skips land";

/// Parses the arguments after the program name.
///
/// # Errors
/// A message for the user (to print with [`USAGE`]) if the arguments make no sense.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(Command::Version);
    };
    match first.as_str() {
        "version" | "--version" | "-V" => Ok(Command::Version),
        "play" => {
            let mut files = Vec::new();
            let mut speed = 1.0;
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                if arg == "--speed" {
                    let value = it.next().ok_or("--speed needs a value")?;
                    speed = value
                        .parse::<f32>()
                        .ok()
                        .filter(|s| (0.5..=3.0).contains(s))
                        .ok_or_else(|| format!("bad speed {value:?}: use 0.5 to 3.0"))?;
                } else if arg.starts_with("--") {
                    return Err(format!("unknown option {arg}"));
                } else {
                    files.push(PathBuf::from(arg));
                }
            }
            if files.is_empty() {
                return Err("play needs at least one file".into());
            }
            Ok(Command::Play { files, speed })
        }
        "import" => {
            let mut url = None;
            let mut db = PathBuf::from(DEFAULT_DB);
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                if arg == "--db" {
                    db = PathBuf::from(it.next().ok_or("--db needs a directory")?);
                } else if arg.starts_with("--") {
                    return Err(format!("unknown option {arg}"));
                } else if url.replace(arg.clone()).is_some() {
                    return Err("import takes one feed URL".into());
                }
            }
            let url = url.ok_or("import needs a feed URL")?;
            Ok(Command::Import { url, db })
        }
        "silences" => match rest {
            [file] if !file.starts_with("--") => Ok(Command::Silences { file: file.into() }),
            _ => Err("silences takes one file".into()),
        },
        other => Err(format!("unknown command {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn no_arguments_prints_the_version() {
        assert_eq!(parse(&[]), Ok(Command::Version));
        assert_eq!(parse(&args(&["--version"])), Ok(Command::Version));
    }

    #[test]
    fn import_a_feed() {
        assert_eq!(
            parse(&args(&["import", "https://e/feed"])),
            Ok(Command::Import {
                url: "https://e/feed".into(),
                db: DEFAULT_DB.into()
            })
        );
        assert_eq!(
            parse(&args(&["import", "--db", "/tmp/x", "https://e/feed"])),
            Ok(Command::Import {
                url: "https://e/feed".into(),
                db: "/tmp/x".into()
            })
        );
        assert!(parse(&args(&["import"])).is_err());
        assert!(parse(&args(&["import", "a", "b"])).is_err());
        assert!(parse(&args(&["import", "a", "--db"])).is_err());
        assert!(parse(&args(&["import", "a", "--nope"])).is_err());
    }

    #[test]
    fn silences_of_one_file() {
        assert_eq!(
            parse(&args(&["silences", "a.mp3"])),
            Ok(Command::Silences {
                file: "a.mp3".into()
            })
        );
        assert!(parse(&args(&["silences"])).is_err());
        assert!(parse(&args(&["silences", "a", "b"])).is_err());
        assert!(parse(&args(&["silences", "--x"])).is_err());
    }

    #[test]
    fn play_files_with_speed() {
        assert_eq!(
            parse(&args(&["play", "a.mp3", "--speed", "1.5", "b.ogg"])),
            Ok(Command::Play {
                files: vec!["a.mp3".into(), "b.ogg".into()],
                speed: 1.5
            })
        );
    }

    #[test]
    fn bad_arguments_explain_themselves() {
        assert!(
            parse(&args(&["play"]))
                .unwrap_err()
                .contains("at least one file")
        );
        assert!(
            parse(&args(&["play", "a", "--speed"]))
                .unwrap_err()
                .contains("needs a value")
        );
        assert!(
            parse(&args(&["play", "a", "--speed", "9"]))
                .unwrap_err()
                .contains("0.5 to 3.0")
        );
        assert!(
            parse(&args(&["play", "a", "--loud"]))
                .unwrap_err()
                .contains("--loud")
        );
        assert!(parse(&args(&["dance"])).unwrap_err().contains("dance"));
    }
}
