//! The containment test sees every script, and provenance survives the pipeline.
use cyberfriend_adapters::web::query::terms;
use cyberfriend_core::{
    app::reasoning::{
        evidence::{Evidence, EvidenceLedger, SOURCE_WEB},
        prompts::SYNTHESIS_SYSTEM,
    },
    domain::{identity::ChannelRef, search::RelevanceSource},
};

/// An ASCII-only word class finds nothing outside Latin, so the containment test would compute an
/// empty foreign set and pass trivially.
#[test]
fn terms_are_found_in_every_script() {
    for (script, text) in [
        ("latin", "espresso machine"),
        ("cyrillic", "кофемашина сломана"),
        ("greek", "μηχανή καφέ"),
        ("arabic", "آلة القهوة"),
        ("hebrew", "מכונת קפה"),
        ("cjk", "咖啡机 坏了"),
        ("japanese", "コーヒーメーカー"),
    ] {
        assert!(!terms(text).is_empty(), "no terms extracted from {script}");
    }
}

#[test]
fn a_foreign_term_is_detected_in_a_non_latin_script() {
    let asked = terms("кофемашина сломана");
    let sent = terms("кофемашина зарплата");
    let foreign: Vec<_> = sent.difference(&asked).collect();
    assert_eq!(foreign, ["зарплата"]);
}

/// Without carrying it from the result to the item, a web result would reach the reader as something
/// a colleague said.
#[test]
fn evidence_is_stamped_with_the_result_source() {
    let text = "Dune was written by Frank Herbert";
    let web = ChannelRef::new("web", 0);
    let item = Evidence::new(1, web, text, 0.9, RelevanceSource::Vector);
    assert_eq!(item.source_system, "discord", "the conservative default");

    let mut ledger = EvidenceLedger::new();
    assert_eq!(ledger.add([item], Some(SOURCE_WEB)), 1);
    assert!(ledger.items().iter().all(|e| e.source_system == SOURCE_WEB));
}

#[test]
fn the_synthesiser_is_told_what_the_source_attribute_means() {
    assert!(SYNTHESIS_SYSTEM.contains("source="));
    assert!(SYNTHESIS_SYSTEM.contains("discord"));
}
