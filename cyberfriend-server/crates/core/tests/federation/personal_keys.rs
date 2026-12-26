//! Recognising a person's CyberWealth connected-app key, by CyberWealth's own shape.
use cyberfriend_core::app::personal_keys::{find_key, last_four, mentions_key};

const SECRET: &str = "a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";

fn key() -> String {
    format!("cwk_live_ABCDEFGHJK_{SECRET}")
}

#[test]
fn the_key_is_43_characters_after_its_prefix() {
    assert_eq!(SECRET.len(), 43);
}

#[test]
fn a_whole_key_is_found() {
    let key = key();
    for text in [
        key.clone(),
        format!("minha chave do cyberwealth é {key}"),
        format!("my key: `{key}`"),
        format!("cwk_test_ABCDEFGHJK_{SECRET}"),
        format!("cwk_dev_ABCDEFGHJK_{SECRET}"),
        format!("{key} and again {key}"),
        format!("é{key}é"),
    ] {
        let found = find_key(&text).unwrap_or_else(|| panic!("{text}"));
        assert!(
            found.starts_with("cwk_") && found.ends_with(SECRET),
            "{text}"
        );
    }
}

#[test]
fn anything_else_is_not_a_key() {
    let key = key();
    for text in [
        "cwk_live_ABCDEFGHJK_short".to_owned(),
        format!("cwk_prod_ABCDEFGHJK_{SECRET}"),
        format!("cwk_live_abcdefghjk_{SECRET}"), // the prefix is upper-case Crockford
        format!("{key}x"),                       // longer than a key
        format!("x{key}"),
        format!("{key} and cwk_live_ZZZZZZZZZZ_{SECRET}"), // two keys: which one?
        "no key here".to_owned(),
    ] {
        assert_eq!(find_key(&text), None, "{text}");
    }
}

#[test]
fn anything_carrying_the_marker_mentions_a_key() {
    let key = key();
    for text in [
        &key,
        "the prefix is CWK_",
        "cwk_live_ABC",
        &format!("x{key}"),
    ] {
        assert!(mentions_key(text), "{text}");
    }
}

#[test]
fn ordinary_text_mentions_no_key() {
    assert!(!mentions_key("what is my budget this month?"));
}

#[test]
fn only_the_last_four_characters_are_shown() {
    assert_eq!(last_four(&key()), "_Zq9");
}
