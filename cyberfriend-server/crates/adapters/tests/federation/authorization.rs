//! The outbound stack holds no route to the corpus.
//!
//! A steered loop cannot reach rows at all: were a database import to appear here, a crafted message
//! would have something to aim at. `cyberfriend-core` does no I/O at all, so its half needs no test.
use std::path::Path;

fn sources() -> Vec<(String, String)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp_client");
    let sources: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            let source = std::fs::read_to_string(&path).unwrap();
            (path.display().to_string(), source)
        })
        .collect();
    assert!(sources.len() >= 9, "the modules were not found");
    sources
}

#[test]
fn the_federation_stack_imports_no_database_library() {
    let banned = [
        "sqlx",
        "cyberfriend_postgres",
        "std::process",
        "tokio::process",
        "TokioChildProcess",
    ];
    for (path, source) in sources() {
        for name in banned {
            assert!(!source.contains(name), "{path} uses {name}");
        }
    }
}

#[test]
fn no_federation_module_mentions_a_connection_string() {
    for (path, source) in sources() {
        for text in ["postgresql", "DATABASE_URL"] {
            assert!(!source.contains(text), "{path} mentions {text}");
        }
    }
}
