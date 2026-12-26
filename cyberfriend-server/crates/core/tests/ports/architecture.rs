//! Structural invariants: easy to state, easy to violate accidentally in a refactor, and expensive
//! to violate.
use cyberfriend_core::domain::search::SearchQuery;

/// Crates that talk to a platform, a model, a database or the network.
const PLATFORM_CRATES: [&str; 17] = [
    "async-openai",
    "axum",
    "cyberfriend-adapters",
    "cyberfriend-postgres",
    "cyberfriend-server",
    "deadpool-postgres",
    "diesel",
    "hyper",
    "poise",
    "reqwest",
    "rmcp",
    "serenity",
    "songbird",
    "sqlx",
    "tokio-postgres",
    "tungstenite",
    "ureq",
];

fn is_platform_crate(name: &str) -> bool {
    PLATFORM_CRATES.contains(&name) || name.starts_with("twilight-")
}

/// The text of one item of a source file, from its declaration to its closing brace.
fn item<'a>(source: &'a str, declaration: &str) -> &'a str {
    let from = &source[source.find(declaration).expect(declaration)..];
    &from[..from.find("\n}").unwrap()]
}

/// The crate holds domain, ports and app, so its dependencies answer for all three layers. A crate
/// that is not listed here cannot be used in its source.
#[test]
fn core_does_not_import_platform_libraries() {
    let manifest = include_str!("../../Cargo.toml");
    let dependencies: Vec<_> = manifest
        .split("\n[")
        .filter(|section| section.starts_with("dependencies]"))
        .flat_map(|section| section.lines().skip(1))
        .filter_map(|line| line.split(['.', '=', ' ']).next())
        .filter(|name| !name.is_empty() && !name.starts_with('#'))
        .collect();
    assert!(dependencies.contains(&"chrono"), "{dependencies:?}");
    // A dependency can also be written as a section of its own.
    assert!(!manifest.contains("dependencies."), "not read by this test");
    let offenders: Vec<_> = dependencies
        .into_iter()
        .filter(|name| is_platform_crate(name))
        .collect();
    assert!(offenders.is_empty(), "{offenders:?}");
}

/// `SearchQuery` is rewritable by the corrective loop: if the readable-channel predicate were a
/// field, "broaden the filters" could widen permissions. `channels` is a preference the asker
/// expressed, and narrowing it can never grant access.
///
/// Naming every field means that adding one stops this compiling, and whoever adds it reads this.
#[test]
fn search_query_exposes_no_permission_field() {
    let SearchQuery {
        text,
        since: _,
        until: _,
        channels,
        authors: _,
        limit: _,
    } = SearchQuery::new("deploy");
    assert_eq!(text, "deploy");
    assert_eq!(channels, None);
}

/// Unfiltered retrieval must be unrepresentable, not merely untested.
#[test]
fn every_content_returning_method_requires_a_viewer() {
    let ports = [
        (
            include_str!("../../src/ports/store.rs"),
            "pub trait SearchBackend",
            4,
        ),
        (
            include_str!("../../src/app/decisions/ports.rs"),
            "pub trait DecisionSearch",
            1,
        ),
    ];
    for (source, declaration, count) in ports {
        let methods: Vec<_> = item(source, declaration).split("fn ").skip(1).collect();
        assert_eq!(methods.len(), count, "{declaration}");
        for method in methods {
            let parameters = &method[..method.find("->").unwrap()];
            assert!(parameters.contains("viewer: &Viewer"), "{parameters}");
        }
    }
}

/// Defaulting to empty fails safe but hides the bug; defaulting to all is the exfiltration bug
/// itself. Requiring the channels surfaces the mistake at the call site.
#[test]
fn viewer_has_no_default_visible_channels() {
    let source = include_str!("../../src/domain/identity.rs");
    assert!(item(source, "pub struct Viewer").contains("pub visible_channels: Channels"));
    let before = &source[..source.find("pub struct Viewer").unwrap()];
    let derive = &before[before.rfind("#[derive(").unwrap()..];
    assert!(!derive.contains("Default"), "{derive}");
    assert!(!source.contains("Default for Viewer"));
}
