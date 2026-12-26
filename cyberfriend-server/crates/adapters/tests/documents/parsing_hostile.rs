//! The hostile-input corpus, run against the parsing path.
//!
//! A parser that rejects an archive bomb but takes the process down with it has not defended
//! anything, so the last test feeds the whole corpus through the real isolated parser, interleaved
//! with files that are fine, and checks that the good ones still come out.
use std::{
    io::Write as _,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use cyberfriend_adapters::documents::{
    isolation::SubprocessParser,
    parsers::parse,
    worker::{Request, SUBCOMMAND},
};
use cyberfriend_core::app::documents::{
    model::{DocumentFormat, SkipReason},
    policy::ParsingLimits,
    ports::DocumentParser,
    sniffing::{SniffResult, classify},
};

use super::documents_corpus::{
    billion_laughs, deeply_nested_xml, docx, docx_bomb, external_entity_xml, malformed_pdf,
    markdown, pdf, test_limits, zip_of_anything,
};

const CHILD: &str = env!("CARGO_BIN_EXE_parse-document-for-tests");

fn classify_it(data: &[u8], filename: &str) -> SniffResult {
    let all = DocumentFormat::ALL.into();
    classify(data, filename, None, &all, &test_limits())
}

fn isolated(limits: ParsingLimits) -> SubprocessParser {
    SubprocessParser::with_command(CHILD, [SUBCOMMAND], limits)
}

/// A parser that runs this shell script instead.
fn scripted(script: &str, limits: ParsingLimits) -> SubprocessParser {
    SubprocessParser::with_command("/bin/sh", ["-c", script], limits)
}

/// Sixteen megabytes: large enough that parsing it takes a while and a lot of memory.
fn large_xml() -> Vec<u8> {
    let elements = "<a>x</a>".repeat(2_000_000);
    format!("<?xml version=\"1.0\"?><r>{elements}</r>").into_bytes()
}

#[test]
fn archive_bomb_is_refused_before_it_is_extracted() {
    assert_eq!(
        classify_it(&docx_bomb(), "quarterly.docx"),
        Err(SkipReason::ExtractedTooLarge)
    );
}

/// The declared sizes are attacker-controlled, so the check at classification time is a cheap
/// first pass, never the guarantee.
#[test]
fn a_bomb_that_slips_past_sniffing_is_stopped_during_extraction() {
    let generous = ParsingLimits {
        max_extracted_bytes: 64 * 1024,
        max_expansion_ratio: 1e9,
        ..Default::default()
    };
    assert_eq!(
        parse(&docx_bomb(), DocumentFormat::Docx, &generous),
        Err(SkipReason::ExtractedTooLarge)
    );
}

/// A bomb that claims to be small: the size is wrong in both of its headers.
#[test]
fn a_bomb_that_lies_about_its_size_is_not_extracted() {
    let mut data = docx_bomb();
    let real = (2 * 1024 * 1024_u32).to_le_bytes();
    let places: Vec<_> = (0..data.len() - 4)
        .filter(|&at| data[at..at + 4] == real)
        .collect();
    assert_eq!(places.len(), 2);
    for at in places {
        data[at..at + 4].copy_from_slice(&100_u32.to_le_bytes());
    }
    assert_eq!(
        classify_it(&data, "quarterly.docx"),
        Ok(DocumentFormat::Docx)
    );
    assert!(parse(&data, DocumentFormat::Docx, &test_limits()).is_err());
}

#[test]
fn malformed_pdf_is_skipped_rather_than_raising() {
    let outcome = parse(&malformed_pdf(), DocumentFormat::Pdf, &test_limits());
    assert!(matches!(
        outcome,
        Err(SkipReason::ParserFailed | SkipReason::Empty)
    ));
}

/// The document points at a file that exists. Nothing is indexed, in XML or in a .docx, which is
/// XML underneath.
#[test]
fn external_entities_are_not_resolved() {
    let hostile = external_entity_xml(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
    let outcome = parse(&hostile, DocumentFormat::Xml, &test_limits());
    assert_eq!(outcome, Err(SkipReason::ParserFailed));

    let hostile = String::from_utf8(hostile).unwrap();
    let docx = super::documents_corpus::archive(&[("word/document.xml", &hostile)]);
    let outcome = parse(&docx, DocumentFormat::Docx, &test_limits());
    assert_eq!(outcome, Err(SkipReason::ParserFailed));
}

#[test]
fn entity_expansion_is_refused() {
    let outcome = parse(&billion_laughs(), DocumentFormat::Xml, &test_limits());
    assert_eq!(outcome, Err(SkipReason::ParserFailed));
}

#[test]
fn deeply_nested_structure_is_abandoned() {
    assert_eq!(
        parse(
            &deeply_nested_xml(5000),
            DocumentFormat::Xml,
            &test_limits()
        ),
        Err(SkipReason::TooDeep)
    );
}

#[test]
fn extension_content_mismatch_is_skipped_either_way() {
    let mismatch = Err(SkipReason::FormatMismatch);
    assert_eq!(classify_it(b"just some notes", "report.pdf"), mismatch);
    assert_eq!(classify_it(&pdf(&["hello"], &[]), "notes.txt"), mismatch);
}

/// Which of the two reasons wins does not matter, only that nothing parses it.
#[test]
fn an_archive_renamed_to_a_document_is_not_parsed() {
    assert!(matches!(
        classify_it(&zip_of_anything(), "report.pdf"),
        Err(SkipReason::NotAllowlisted | SkipReason::FormatMismatch)
    ));
}

#[tokio::test]
async fn the_isolated_parser_returns_real_text_for_a_good_file() {
    let data = pdf(&["quarterly numbers"], &[("Title", "Q3")]);
    let outcome = isolated(test_limits())
        .parse(&data, DocumentFormat::Pdf, "q.pdf")
        .await;
    assert_eq!(outcome, parse(&data, DocumentFormat::Pdf, &test_limits()));
    assert!(outcome.unwrap().text().contains("quarterly"));
}

/// The limit is enforced from outside the parser. The call comes back at roughly the limit, both
/// when the parser is slow and when it never returns.
#[tokio::test]
async fn a_parser_that_hangs_is_killed_rather_than_waited_on() {
    let limits = |max_seconds| ParsingLimits {
        max_seconds,
        ..Default::default()
    };
    let hung = scripted("exec sleep 60", limits(0.5));
    let slow = isolated(limits(0.02));
    for (parser, data) in [(hung, b"<a/>".to_vec()), (slow, large_xml())] {
        let started = Instant::now();
        let outcome = parser.parse(&data, DocumentFormat::Xml, "slow.xml").await;
        assert_eq!(outcome, Err(SkipReason::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

/// A killed child is gone, not left running.
#[tokio::test]
async fn a_killed_parser_leaves_no_process_behind() {
    let marker = format!("sleep 6{}", std::process::id());
    let limits = ParsingLimits {
        max_seconds: 0.3,
        ..Default::default()
    };
    let outcome = scripted(&format!("exec {marker}"), limits)
        .parse(b"x", DocumentFormat::PlainText, "x.txt")
        .await;
    assert_eq!(outcome, Err(SkipReason::TimedOut));
    let running = std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|process| std::fs::read(process.path().join("cmdline")).ok())
        .any(|line| line.starts_with(marker.replace(' ', "\0").as_bytes()));
    assert!(!running);
}

/// The parent's environment holds every credential of the deployment.
#[tokio::test]
async fn the_child_gets_no_environment() {
    assert!(std::env::var_os("HOME").is_some() && std::env::var_os("CARGO_PKG_NAME").is_some());
    let script = r#"printf '{"document":{"title":"home=%s%s","metadata":[],"segments":[]}}' \
        "$HOME" "$CARGO_PKG_NAME""#;
    let document = scripted(script, test_limits())
        .parse(b"x", DocumentFormat::PlainText, "x.txt")
        .await
        .unwrap();
    assert_eq!(document.title.as_deref(), Some("home="));
}

#[tokio::test]
async fn a_child_that_crashes_or_answers_nonsense_is_a_skipped_file() {
    for script in [
        "exit 1",
        "kill -SEGV $$",
        "echo not json",
        "true",
        r#"echo '{"skipped":"invented"}'"#,
        r#"echo '{"skipped":"empty"}'; exit 3"#,
    ] {
        let outcome = scripted(script, test_limits())
            .parse(b"x", DocumentFormat::PlainText, "x.txt")
            .await;
        assert_eq!(outcome, Err(SkipReason::ParserFailed), "{script}");
    }
    let missing = SubprocessParser::with_command("/nonexistent", [SUBCOMMAND], test_limits());
    let outcome = missing.parse(b"x", DocumentFormat::PlainText, "x").await;
    assert_eq!(outcome, Err(SkipReason::ParserFailed));
}

/// The kernel holds the limits of a child that has not been given its input yet, so they apply
/// before it reads any of it.
#[cfg(target_os = "linux")]
#[test]
fn the_child_limits_itself_before_it_reads_the_file() {
    let request = serde_json::to_string(&Request::new(DocumentFormat::PlainText, &test_limits()));
    let mut child = Command::new(CHILD)
        .args([SUBCOMMAND, &request.unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let soft_limit = |name: &str| {
        let limits = std::fs::read_to_string(format!("/proc/{}/limits", child.id())).unwrap();
        let line = limits.lines().find_map(|line| line.strip_prefix(name));
        line.unwrap().split_whitespace().next().unwrap().to_owned()
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let expected = [
        ("Max address space", "268435456"),
        // One second more than the wall clock allows.
        ("Max cpu time", "6"),
    ];
    while expected
        .iter()
        .any(|(name, value)| soft_limit(name) != *value)
    {
        assert!(Instant::now() < deadline, "the limits were never set");
        std::thread::sleep(Duration::from_millis(5));
    }
    child.stdin.take().unwrap().write_all(b"text").unwrap();
    assert!(child.wait().unwrap().success());
}

/// The same file is parsed when there is room for it.
#[tokio::test]
async fn a_parser_that_needs_too_much_memory_dies_alone() {
    let data = "<a>x</a>".repeat(200_000);
    let data = format!("<r>{data}</r>").into_bytes();
    let limits = |megabytes: usize| ParsingLimits {
        max_memory_bytes: megabytes * 1024 * 1024,
        ..Default::default()
    };
    let roomy = isolated(limits(512));
    let outcome = roomy.parse(&data, DocumentFormat::Xml, "big.xml").await;
    assert!(outcome.is_ok());
    let cramped = isolated(limits(24));
    let outcome = cramped.parse(&data, DocumentFormat::Xml, "big.xml").await;
    assert_eq!(outcome, Err(SkipReason::ParserFailed));
}

/// Every bad file is skipped, and no bad file prevents the file after it from being indexed.
#[tokio::test]
async fn the_whole_corpus_is_survived_and_good_files_still_index() {
    let parser = isolated(test_limits());
    let runbook = docx(&[("Runbook", 1), ("Step one.", 0)], &[], &[]);
    let corpus = [
        ("bomb.docx", docx_bomb(), DocumentFormat::Docx, false),
        (
            "good.pdf",
            pdf(&["rollout plan"], &[]),
            DocumentFormat::Pdf,
            true,
        ),
        ("broken.pdf", malformed_pdf(), DocumentFormat::Pdf, false),
        (
            "notes.md",
            markdown(&[("Scope", "one line")]),
            DocumentFormat::Markdown,
            true,
        ),
        (
            "xxe.xml",
            external_entity_xml("/etc/hosts"),
            DocumentFormat::Xml,
            false,
        ),
        (
            "deep.xml",
            deeply_nested_xml(5000),
            DocumentFormat::Xml,
            false,
        ),
        ("runbook.docx", runbook, DocumentFormat::Docx, true),
    ];
    let mut indexed = Vec::new();
    for (name, data, format, should_index) in corpus {
        let outcome = parser.parse(&data, format, name).await;
        assert_eq!(outcome.is_ok(), should_index, "{name}: {outcome:?}");
        if outcome.is_ok() {
            indexed.push(name);
        }
    }
    assert_eq!(indexed, ["good.pdf", "notes.md", "runbook.docx"]);
}
