//! The built binary, started as a process.
#![allow(clippy::unwrap_used)]
use cyberfriend_adapters::documents::{isolation::SubprocessParser, worker::SUBCOMMAND};
use cyberfriend_core::app::documents::{
    model::{DocumentFormat, SkipReason},
    policy::ParsingLimits,
    ports::DocumentParser,
};

const BINARY: &str = env!("CARGO_BIN_EXE_cyberfriend");

fn parser(limits: ParsingLimits) -> SubprocessParser {
    SubprocessParser::with_command(BINARY, [SUBCOMMAND], limits)
}

#[tokio::test]
async fn it_parses_documents_as_its_own_child() {
    let text = "# Notes\n\nThe deploy moved to Friday.";
    let parsed = parser(ParsingLimits::default())
        .parse(text.as_bytes(), DocumentFormat::Markdown, "notes.md")
        .await
        .unwrap();
    let all: Vec<_> = parsed.segments.iter().map(|s| s.text.as_str()).collect();
    assert!(all.join("\n").contains("moved to Friday"), "{all:?}");
}

/// The limit reaches the kernel: a child that may not allocate cannot answer.
#[tokio::test]
async fn its_child_is_bound_by_the_memory_limit() {
    let limits = ParsingLimits {
        max_memory_bytes: 1 << 20,
        ..ParsingLimits::default()
    };
    let refused = parser(limits)
        .parse(&[b'a'; 4096], DocumentFormat::PlainText, "a.txt")
        .await;
    assert_eq!(refused.unwrap_err(), SkipReason::ParserFailed);
}

#[test]
fn a_refused_start_never_prints_the_database_password() {
    let output = std::process::Command::new(BINARY)
        .arg("migrate")
        .env_clear()
        .env("DATABASE_URL", "mysql://bot:s3cret@db/chat")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let printed = [output.stdout, output.stderr].concat();
    assert!(!String::from_utf8(printed).unwrap().contains("s3cret"));
}

/// What the container's health check runs.
#[test]
fn the_probe_passes_only_on_a_200() {
    use std::io::{Read, Write};
    let probe = |status: &'static str| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/ready", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let read = stream.read(&mut [0; 1024]).unwrap();
            assert!(read > 0);
            write!(stream, "HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n").unwrap();
        });
        let output = std::process::Command::new(BINARY)
            .args(["probe", &url])
            .output()
            .unwrap();
        server.join().unwrap();
        output.status.success()
    };
    assert!(probe("200 OK"));
    assert!(!probe("503 Service Unavailable"));
}
