//! Parses one document as the server's binary does, for the tests to start.
use std::process::ExitCode;

fn main() -> ExitCode {
    cyberfriend_adapters::documents::worker::run_if_requested(std::env::args())
        .unwrap_or(ExitCode::FAILURE)
}
