// SPDX-License-Identifier: GPL-3.0-or-later
//! `silences <file>`: the silences smart skip finds in a file, and where each gesture lands
//! from every minute, with the default settings (10: tuning, O15).

use std::fmt::Write as _;
use std::path::Path;

use audio_engine::decode::{Decoder, SymphoniaDecoder};
use audio_engine::silence::{LevelMeter, SilenceRules, find_silences};
use podist_core::skip::{self, Direction, Silence, SkipSettings, Tap, resolve_skip};

/// Decodes `file` and prints its report.
///
/// # Errors
/// If the file can't be opened or decoded.
pub fn run(file: &Path) -> Result<(), String> {
    let f = std::fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut decoder = SymphoniaDecoder::open(Box::new(f)).map_err(|e| e.to_string())?;
    let mut meter = LevelMeter::new();
    let mut chunk = Vec::new();
    while decoder.next_chunk(&mut chunk).map_err(|e| e.to_string())? {
        meter.push(decoder.format(), &chunk);
    }
    let rules = SilenceRules {
        below_reference_db: skip::SILENCE_BELOW_REFERENCE_DB,
        floor_dbfs: skip::SILENCE_FLOOR_DBFS,
        min_ms: skip::SILENCE_KEPT_MS,
    };
    let silences: Vec<Silence> = find_silences(meter.levels(), &rules, true)
        .into_iter()
        .map(|s| Silence {
            start_ms: s.start_ms,
            end_ms: s.end_ms,
        })
        .collect();
    print!(
        "{}",
        report(&silences, meter.measured_ms(), &SkipSettings::default())
    );
    Ok(())
}

/// `m:ss.mmm`
fn time(ms: u64) -> String {
    format!("{}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

/// The silences (those long enough for `settings` marked), then from every minute where a
/// double tap and a smart single tap land each way (`*`: on a silence).
fn report(silences: &[Silence], duration_ms: u64, settings: &SkipSettings) -> String {
    let mut out = String::new();
    let long = silences
        .iter()
        .filter(|s| s.end_ms - s.start_ms >= settings.min_silence_ms)
        .count();
    let _ = writeln!(
        out,
        "{} silences in {} ({long} from {} ms, which skips use)",
        silences.len(),
        time(duration_ms),
        settings.min_silence_ms
    );
    for s in silences {
        let len = s.end_ms - s.start_ms;
        let mark = if len >= settings.min_silence_ms {
            ""
        } else {
            "  (short)"
        };
        let _ = writeln!(out, "  {}  {:>5} ms{mark}", time(s.start_ms), len);
    }
    let smart = SkipSettings {
        smart_single: true,
        ..*settings
    };
    let _ = writeln!(
        out,
        "\nfrom        double fwd    double back   single fwd    single back"
    );
    let land = |pos, direction, tap, settings: &SkipSettings| {
        let l = resolve_skip(pos, direction, tap, settings, silences, Some(duration_ms));
        format!(
            "{}{}",
            time(l.ms),
            if l.silence.is_some() { "*" } else { " " }
        )
    };
    for pos in (0..duration_ms).step_by(60_000) {
        let _ = writeln!(
            out,
            "{}    {}  {}  {}  {}",
            time(pos),
            land(pos, Direction::Forward, Tap::Double, settings),
            land(pos, Direction::Back, Tap::Double, settings),
            land(pos, Direction::Forward, Tap::Single, &smart),
            land(pos, Direction::Back, Tap::Single, &smart),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_silences_and_landings() {
        let silences = [
            Silence {
                start_ms: 70_000,
                end_ms: 71_000,
            },
            Silence {
                start_ms: 100_000,
                end_ms: 100_400,
            },
        ];
        let r = report(&silences, 150_000, &SkipSettings::default());
        assert_eq!(
            r,
            "2 silences in 2:30.000 (1 from 600 ms, which skips use)\n\
             \x20 1:10.000   1000 ms\n\
             \x20 1:40.000    400 ms  (short)\n\
             \n\
             from        double fwd    double back   single fwd    single back\n\
             0:00.000    1:10.850*  0:00.000   0:30.000   0:00.000 \n\
             1:00.000    1:10.850*  0:45.000   1:10.850*  0:45.000 \n\
             2:00.000    2:30.000   1:10.850*  2:30.000   1:10.850*\n"
        );
    }

    #[test]
    fn decodes_a_file() {
        let path = format!(
            "{}/../audio-engine/tests/fixtures/tone_44k_stereo.flac",
            env!("CARGO_MANIFEST_DIR")
        );
        run(Path::new(&path)).unwrap();
        assert!(run(Path::new("/nonexistent.flac")).is_err());
    }
}
