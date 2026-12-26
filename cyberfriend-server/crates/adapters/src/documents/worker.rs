//! The child process that parses one untrusted file.
//!
//! The binary runs itself as `parse-document <request>`, with the file on standard input and the
//! [`Response`] on standard output. Everything about this process is disposable, which is the
//! point: it bounds its own memory and CPU time before it reads the file, and its parent kills it
//! when the wall clock runs out. A crash here costs one attachment.
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};

use cyberfriend_core::app::documents::{
    model::{DocumentFormat, Metadata, SkipReason},
    policy::ParsingLimits,
};
use rlimit::{INFINITY, Resource};
use serde::{Deserialize, Serialize};

use super::parsers;

/// The hidden subcommand the binary is started with.
pub const SUBCOMMAND: &str = "parse-document";

/// What to parse and under which limits. Passed as an argument, so that the limits apply before
/// the first byte of the file is read.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub format: String,
    pub max_input_bytes: usize,
    pub max_extracted_bytes: usize,
    pub max_seconds: f64,
    pub max_memory_bytes: usize,
    pub max_nesting_depth: usize,
}

impl Request {
    pub fn new(format: DocumentFormat, limits: &ParsingLimits) -> Self {
        Self {
            format: format.as_str().into(),
            max_input_bytes: limits.max_input_bytes,
            max_extracted_bytes: limits.max_extracted_bytes,
            max_seconds: limits.max_seconds,
            max_memory_bytes: limits.max_memory_bytes,
            max_nesting_depth: limits.max_nesting_depth,
        }
    }

    fn limits(&self) -> ParsingLimits {
        ParsingLimits {
            max_input_bytes: self.max_input_bytes,
            max_extracted_bytes: self.max_extracted_bytes,
            max_seconds: self.max_seconds,
            max_memory_bytes: self.max_memory_bytes,
            max_nesting_depth: self.max_nesting_depth,
            ..Default::default()
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Document {
        title: Option<String>,
        metadata: Metadata,
        /// Text, location and heading level.
        segments: Vec<(String, String, u8)>,
    },
    /// A [`SkipReason`].
    Skipped(String),
}

/// Bounds this process. To be called before it reads anything.
///
/// The address space is what an allocation bomb exhausts. The CPU limit is a backstop for a parser
/// that spins: the parent's wall-clock kill is the primary control, but this one works even if the
/// parent is not watching.
///
/// A platform that refuses a limit still has the wall-clock kill and the process boundary; losing
/// one of four controls is not a reason to refuse to parse.
fn apply_limits(limits: &ParsingLimits) {
    let cpu_seconds = (limits.max_seconds as u64).saturating_add(1);
    for (resource, value) in [
        (Resource::AS, limits.max_memory_bytes as u64),
        (Resource::CPU, cpu_seconds),
    ] {
        let _ = resource.get().and_then(|(_, hard)| {
            let ceiling = if hard == INFINITY {
                value
            } else {
                value.min(hard)
            };
            resource.set(ceiling, hard)
        });
    }
}

fn respond(request: &str) -> Response {
    let failed = || Response::Skipped(SkipReason::ParserFailed.as_str().into());
    let Ok(request) = serde_json::from_str::<Request>(request) else {
        return failed();
    };
    let limits = request.limits();
    apply_limits(&limits);

    let Some(format) = DocumentFormat::parse(&request.format) else {
        return failed();
    };
    let mut data = Vec::new();
    let mut input = io::stdin().lock().take(limits.max_input_bytes as u64);
    if input.read_to_end(&mut data).is_err() {
        return failed();
    }
    match parsers::parse(&data, format, &limits) {
        Ok(document) => Response::Document {
            title: document.title,
            metadata: document.metadata,
            segments: document
                .segments
                .into_iter()
                .map(|s| (s.text, s.location, s.heading_level))
                .collect(),
        },
        Err(reason) => Response::Skipped(reason.as_str().into()),
    }
}

/// Runs the child if these are its arguments (the program's name first), and returns how to exit.
///
/// Call it first thing in `main`, before starting a runtime or any other thread: their stacks count
/// against the memory limit.
pub fn run_if_requested(arguments: impl IntoIterator<Item = String>) -> Option<ExitCode> {
    let mut arguments = arguments.into_iter().skip(1);
    if arguments.next()? != SUBCOMMAND {
        return None;
    }
    let response = respond(&arguments.next().unwrap_or_default());
    let mut output = io::BufWriter::new(io::stdout().lock());
    let written = serde_json::to_writer(&mut output, &response)
        .map_err(io::Error::from)
        .and_then(|()| output.flush());
    Some(if written.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
