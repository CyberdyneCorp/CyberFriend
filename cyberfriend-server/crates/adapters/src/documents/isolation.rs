//! Running a parser where it cannot hurt anything.
//!
//! A parser cannot enforce its own timeout: the failure mode that matters is the one where it
//! stops returning at all. So parsing happens in a child process, which is killed when the clock
//! runs out, not asked to stop. The worst an uploaded file can do is consume that process.
//!
//! The child gets an empty environment: the parent's holds every credential of the deployment.
use std::{ffi::OsString, io, path::PathBuf, process::Stdio, time::Duration};

use anyhow::ensure;
use async_trait::async_trait;
use cyberfriend_core::app::documents::{
    model::{DocumentFormat, ExtractedDocument, ParseOutcome, SkipReason, TextSegment},
    policy::ParsingLimits,
    ports::DocumentParser,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::timeout,
};

use super::worker::{Request, Response, SUBCOMMAND};

/// How long to wait for a killed child to be gone.
const KILL_GRACE: Duration = Duration::from_secs(1);

/// A [`DocumentParser`] that parses in a killable child process.
pub struct SubprocessParser {
    program: PathBuf,
    arguments: Vec<OsString>,
    limits: ParsingLimits,
}

impl SubprocessParser {
    /// Runs the current binary, whose `main` must start with
    /// [`worker::run_if_requested`](super::worker::run_if_requested).
    pub fn new(limits: ParsingLimits) -> io::Result<Self> {
        let program = std::env::current_exe()?;
        Ok(Self::with_command(program, [SUBCOMMAND], limits))
    }

    /// Runs `program` with `arguments`, to which the request is added.
    pub fn with_command<A: Into<OsString>>(
        program: impl Into<PathBuf>,
        arguments: impl IntoIterator<Item = A>,
        limits: ParsingLimits,
    ) -> Self {
        Self {
            program: program.into(),
            arguments: arguments.into_iter().map(Into::into).collect(),
            limits,
        }
    }

    fn spawn(&self, format: DocumentFormat) -> anyhow::Result<Child> {
        let request = serde_json::to_string(&Request::new(format, &self.limits))?;
        let child = Command::new(&self.program)
            .args(&self.arguments)
            .arg(request)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(child)
    }

    /// Feeds the file to the child and reads its answer.
    async fn exchange(&self, child: &mut Child, data: &[u8]) -> anyhow::Result<Response> {
        let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            anyhow::bail!("the child has no pipes");
        };
        // A child that failed early leaves the pipe broken; its exit status tells.
        let send = async move {
            let _ = input.write_all(data).await;
        };
        // An answer that would not fit in the child's memory is not one of ours.
        let mut output = output.take(self.limits.max_memory_bytes as u64);
        let mut answer = Vec::new();
        let ((), received) = tokio::join!(send, output.read_to_end(&mut answer));
        received?;
        drop(output);
        // A crash, or the signal that enforces the memory or CPU limit.
        let status = child.wait().await?;
        ensure!(status.success(), "the child ended with {status}");
        Ok(serde_json::from_slice(&answer)?)
    }
}

/// Kills rather than terminates: a parser that spins never handles a polite signal.
async fn kill(child: &mut Child) {
    if !matches!(timeout(KILL_GRACE, child.kill()).await, Ok(Ok(()))) {
        tracing::error!(pid = child.id(), "document.parser_unkillable");
    }
}

fn outcome(response: Response, format: DocumentFormat) -> ParseOutcome {
    match response {
        Response::Skipped(reason) => {
            Err(SkipReason::parse(&reason).unwrap_or(SkipReason::ParserFailed))
        }
        Response::Document {
            title,
            metadata,
            segments,
        } => Ok(ExtractedDocument {
            media_type: format,
            segments: segments
                .into_iter()
                .map(|(text, location, level)| TextSegment::heading(text, location, level))
                .collect(),
            title: title.filter(|title| !title.is_empty()),
            metadata,
        }),
    }
}

#[async_trait]
impl DocumentParser for SubprocessParser {
    async fn parse(&self, data: &[u8], format: DocumentFormat, filename: &str) -> ParseOutcome {
        if data.len() > self.limits.max_input_bytes {
            return Err(SkipReason::TooLarge);
        }
        let crashed = |error: anyhow::Error| {
            let format = format.as_str();
            tracing::warn!(filename, format, %error, "document.parser_crashed");
            SkipReason::ParserFailed
        };
        let mut child = self.spawn(format).map_err(crashed)?;
        let exchange = self.exchange(&mut child, data);
        let Ok(answer) = timeout(self.limits.timeout(), exchange).await else {
            kill(&mut child).await;
            return Err(SkipReason::TimedOut);
        };
        outcome(answer.map_err(crashed)?, format)
    }
}
