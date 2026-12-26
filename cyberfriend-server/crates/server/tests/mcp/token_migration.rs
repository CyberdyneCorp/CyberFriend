//! The table of tokens belongs to the schema, not to a process.
use std::{fs, path::Path};

/// The guard on a live credential is looked up by person, and only among live ones.
#[test]
fn both_index_the_live_credential_lookup() {
    let schema = include_str!("../../../postgres/migrations/0001_python_release_0037.sql");
    let index = schema
        .lines()
        .find(|line| line.contains("ix_mcp_token_person"));
    assert!(index.unwrap().contains("(revoked_at IS NULL)"));
}

/// A table that a service creates hides a database nobody migrated.
#[test]
fn no_service_creates_its_own_token_schema() {
    let mut directories = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut read = 0;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            assert!(!source.contains("CREATE TABLE"), "{}", path.display());
            read += 1;
        }
    }
    assert!(read > 10, "the sources were not found");
}
