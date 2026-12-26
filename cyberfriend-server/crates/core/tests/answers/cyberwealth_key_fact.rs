//! The CyberWealth connected-app key, listed, shown and forgotten like a personal fact.
//!
//! "What do you know about me?" lists it by its last four characters in a direct message and never
//! mentions it in a channel, "what's my CyberWealth key?" answers the same way, and "forget my
//! CyberWealth key" deletes it alone. Showing it never opens the sealed key.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        fact_replies::{key_forgotten_reply, key_line, key_shown_reply},
        language::Language::{English, Portuguese},
        personal_keys::{CYBERWEALTH, PersonalKeyStore, PersonalKeys, last_four},
        routing::{FactAction, fact_intent},
    },
    ports::{facts::FactKind, privacy::HeldKey},
};

use crate::support::{
    facts::{Desk, LEO, row},
    keys::{CONNECTED_AT, MemoryKeyStore},
    person, utc,
};

const ASKED: &str = "what's my cyberwealth key?";

fn key() -> String {
    format!("cwk_live_ABCDEFGHJK_{}Nd4k", "x".repeat(39))
}

fn held() -> HeldKey {
    HeldKey {
        service: CYBERWEALTH.into(),
        last4: last_four(&key()).into(),
        connected_at: utc(CONNECTED_AT),
    }
}

struct Keyed {
    desk: Desk,
    keys: Arc<MemoryKeyStore>,
}

impl Keyed {
    fn without_a_key() -> Self {
        let keys = Arc::new(MemoryKeyStore::default());
        let mut desk = Desk::new();
        let held = PersonalKeys::new(keys.clone());
        desk.asks = desk.asks.with_personal_keys(Arc::new(held));
        Self { desk, keys }
    }

    async fn new() -> Self {
        let keyed = Self::without_a_key();
        let saved = keyed.keys.save(&person(LEO), CYBERWEALTH, &key()).await;
        assert!(saved.unwrap().is_some());
        keyed
    }

    fn holds_a_key(&self) -> bool {
        !self.keys.stored().is_empty()
    }

    /// Answering never read the plaintext key.
    fn never_opened(&self) -> bool {
        self.keys.opened.lock().unwrap().is_empty()
    }
}

// --- recognising the request -----------------------------------------------------

#[test]
fn key_requests_are_recognised_in_both_languages() {
    use FactAction::{ForgetKey, Show, ShowKey};
    for (text, action) in [
        ("esqueça minha chave do cyberwealth", ForgetKey),
        ("apague minha chave do cyberwealth", ForgetKey),
        ("Esquece a minha chave do CyberWealth, por favor", ForgetKey),
        ("forget my cyberwealth key", ForgetKey),
        ("delete my CyberWealth API key", ForgetKey),
        ("qual é a minha chave do cyberwealth?", ShowKey),
        ("qual a minha chave do CyberWealth", ShowKey),
        ("você tem minha chave do cyberwealth?", ShowKey),
        ("what's my cyberwealth key?", ShowKey),
        ("do you have my CyberWealth key?", ShowKey),
        ("o que você sabe sobre mim?", Show),
        ("what do you know about me?", Show),
    ] {
        let intent = fact_intent(text).unwrap_or_else(|| panic!("{text}"));
        assert_eq!((intent.action, intent.kind), (action, None), "{text}");
    }
}

#[test]
fn forgetting_a_fact_is_not_forgetting_the_key() {
    for (text, kind) in [
        ("esqueça meu email", FactKind::Email),
        ("forget my wallet", FactKind::EthWallet),
    ] {
        let intent = fact_intent(text).unwrap();
        let found = (intent.action, intent.kind);
        assert_eq!(found, (FactAction::Forget, Some(kind)), "{text}");
    }
}

#[test]
fn other_mentions_of_the_key_are_ordinary_questions() {
    for text in [
        "what is my cyberwealth portfolio?",
        "minha chave do cyberwealth expirou",
        "how do I create a cyberwealth key?",
    ] {
        assert_eq!(fact_intent(text), None, "{text}");
    }
}

// --- the replies --------------------------------------------------------------------

#[test]
fn the_key_is_shown_by_its_last_four_characters_only() {
    assert_eq!(key_line(&held(), English), "• CyberWealth key: `…Nd4k`");
    assert_eq!(
        key_line(&held(), Portuguese),
        "• Chave do CyberWealth: `…Nd4k`"
    );
    for language in [English, Portuguese] {
        let shown = key_shown_reply(Some(&held()), true, language);
        assert!(shown.contains("Nd4k"));
        assert!(!shown.contains("xxxx") && !shown.contains("cwk_"));
    }
}

#[test]
fn in_a_channel_the_reply_is_the_same_whether_or_not_a_key_is_held() {
    for language in [English, Portuguese] {
        let shown = key_shown_reply(Some(&held()), false, language);
        assert_eq!(shown, key_shown_reply(None, false, language));
        assert!(!shown.contains("Nd4k"));
    }
}

#[test]
fn the_forgotten_reply_is_in_the_askers_language() {
    assert_eq!(
        key_forgotten_reply(English),
        "Done. I don't have a CyberWealth key for you any more."
    );
    assert_eq!(
        key_forgotten_reply(Portuguese),
        "Pronto. Não tenho mais sua chave do CyberWealth."
    );
}

// --- through the ask service -----------------------------------------------------------

#[tokio::test]
async fn the_dm_listing_includes_the_key_masked() {
    let keyed = Keyed::new().await;
    keyed.desk.dm("call me Leo").await;
    let shown = keyed.desk.dm("o que você sabe sobre mim?").await;
    assert!(shown.contains("Chave do CyberWealth: `…Nd4k`"));
    assert!(shown.contains("Leo"));
    assert!(!shown.contains("xxxx"));
    assert!(keyed.never_opened());
}

/// Through the front door; that the running process attaches the store is tested with composition.
#[tokio::test]
async fn the_dm_listing_shows_a_key_held_with_no_facts() {
    let keyed = Keyed::new().await;
    let shown = keyed.desk.dm("what do you know about me?").await;
    assert!(shown.starts_with("Here's what you've asked me to remember:"));
    assert!(shown.contains("CyberWealth key: `…Nd4k`"));
}

#[tokio::test]
async fn a_channel_listing_never_mentions_the_key() {
    let keyed = Keyed::new().await;
    keyed.desk.dm("call me Leo").await;
    for text in ["o que você sabe sobre mim?", "what do you know about me?"] {
        let shown = keyed.desk.channel(text).await.to_lowercase();
        for word in ["nd4k", "cyberwealth", "chave"] {
            assert!(!shown.contains(word), "{text}: {word}");
        }
    }
    assert!(keyed.never_opened());
}

#[tokio::test]
async fn asking_for_the_key_answers_masked_in_a_dm_and_says_none_otherwise() {
    let keyed = Keyed::new().await;
    let shown = keyed.desk.dm("qual é a minha chave do cyberwealth?").await;
    assert_eq!(shown, "• Chave do CyberWealth: `…Nd4k`");
    assert!(keyed.never_opened());
    let missing = Keyed::without_a_key().desk.dm(ASKED).await;
    assert!(missing.starts_with("I don't have a CyberWealth key saved for you."));
}

#[tokio::test]
async fn asking_for_the_key_in_a_channel_gives_the_direct_only_reply() {
    for keyed in [Keyed::new().await, Keyed::without_a_key()] {
        assert_eq!(
            keyed.desk.channel(ASKED).await,
            "I only show your CyberWealth key in a direct message. Ask me there."
        );
    }
}

#[tokio::test]
async fn forgetting_the_key_deletes_it_and_no_fact() {
    let keyed = Keyed::new().await;
    keyed.desk.dm("my email is leo@example.com").await;
    let done = keyed.desk.dm("esqueça minha chave do cyberwealth").await;
    assert_eq!(done, "Pronto. Não tenho mais sua chave do CyberWealth.");
    assert!(!keyed.holds_a_key());
    let email = row(LEO, FactKind::Email, "leo@example.com");
    assert_eq!(keyed.desk.rows(), [email]);
}

#[tokio::test]
async fn forgetting_a_fact_keeps_the_key() {
    let keyed = Keyed::new().await;
    keyed.desk.dm("my email is leo@example.com").await;
    keyed.desk.dm("forget my email").await;
    assert!(keyed.holds_a_key() && keyed.desk.rows().is_empty());
}

#[tokio::test]
async fn forgetting_everything_you_know_includes_the_key() {
    let keyed = Keyed::new().await;
    keyed.desk.dm("my email is leo@example.com").await;
    keyed.desk.dm("forget everything you know about me").await;
    assert!(!keyed.holds_a_key() && keyed.desk.rows().is_empty());
}

#[tokio::test]
async fn a_new_key_replaces_the_old_one_in_the_listing() {
    let keyed = Keyed::new().await;
    let new = format!("cwk_live_ABCDEFGHJK_{}Zq9w", "y".repeat(39));
    let message = format!("minha chave do cyberwealth é {new}");
    let keys = PersonalKeys::new(keyed.keys.clone());
    keys.connect(&person(LEO), &message, true).await.unwrap();

    let shown = keyed.desk.dm("o que você sabe sobre mim?").await;

    assert!(shown.contains("`…Zq9w`") && !shown.contains("Nd4k"));
    let stored = [(person(LEO), CYBERWEALTH.to_owned(), new)];
    assert_eq!(keyed.keys.stored(), stored);
}

#[tokio::test]
async fn without_a_key_store_the_requests_are_still_answered() {
    let desk = Desk::new();
    let forgotten = desk.dm("forget my cyberwealth key").await;
    assert!(forgotten.starts_with("Done."));
    let missing = desk.dm(ASKED).await;
    assert!(missing.starts_with("I don't have a CyberWealth key"));
}
