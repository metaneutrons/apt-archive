mod archive;
mod aur;
mod channel;
mod command;
mod crates_io;
mod deb;
mod handoff;
mod handover;
mod homebrew;
mod manifest;
mod process;
mod receipt;
mod registry;
mod release_time;
mod snapshot;
mod sparkle;

#[cfg(test)]
mod tests;

fn main() {
    if let Err(error) = command::run() {
        eprintln!("::error::{error}");
        std::process::exit(1);
    }
}
