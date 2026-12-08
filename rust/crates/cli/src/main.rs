// SPDX-License-Identifier: GPL-3.0-or-later
//! podist desktop dev tool.

mod args;
mod play;

use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match args::parse(&argv) {
        Ok(args::Command::Version) => {
            println!("podist {}", podist_core::version());
            ExitCode::SUCCESS
        }
        Ok(args::Command::Play { files, speed }) => match play::run(&files, speed) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("{e}\n{}", args::USAGE);
            ExitCode::from(2)
        }
    }
}
