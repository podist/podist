// SPDX-License-Identifier: GPL-3.0-or-later
//! Command-line parsing. Small enough not to need a parser crate yet.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Prints the version.
    Version,
    /// Plays files in order, gaplessly (M1).
    Play { files: Vec<PathBuf>, speed: f32 },
}

pub const USAGE: &str = "\
usage: podist-cli                               print the version
       podist-cli play <file>... [--speed X]    play files in order (0.5-3.0x)";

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
