//! `/account create` through the assembled process, a fake provisioner and a real database.
//!
//! Asked in a channel, the consent continues in a direct message that shows the exact name, email and
//! language, what the invitation means, and that the account outlives Delete everything. Only [Confirm]
//! sends anything, and what it sends is those three values, whatever else the person has on file. A
//! second request within a day is refused and nothing is sent. [Link my account] sends a link that
//! works once, and only a hash of its code is stored. Without a saved email the address is typed into a
//! form, and is not saved as a fact.
use std::sync::Arc;

use cyberfriend_core::{
    app::accounts::{code_digest, email_hmac},
    testing::account_provisioner::RecordingProvisioner,
};
use serde_json::json;
use url::Url;

use crate::{
    discord_wire::Sent,
    harness::{Deployment, E2EBot, GENERAL, process::PROVISIONING_KEY},
    richer_facts::{EMAIL, INTRODUCTION},
};

const CONSOLE: &str = "https://console.e2e.test";

/// The process with accounts on, whose links lead to `public_url`.
pub async fn with_accounts(public_url: &str) -> (E2EBot, Arc<RecordingProvisioner>) {
    let provisioner = Arc::new(RecordingProvisioner::default());
    let given = provisioner.clone();
    let changes = [
        ("ACCOUNT_PROVISIONING_ENABLED", "true"),
        ("PROVISIONING_EMAIL_KEY", PROVISIONING_KEY),
        ("ADMIN_PUBLIC_URL", public_url),
    ];
    let deployment = Deployment::with(&changes);
    let bot = deployment
        .edges(move |edges| edges.account_provisioner = Some(given))
        .start()
        .await;
    (bot, provisioner)
}

/// The code of the link to `public_url` in a message.
pub fn link_code(sent: &[Sent], public_url: &str) -> String {
    let texts: Vec<String> = sent.iter().map(Sent::text).collect();
    let words = texts.iter().flat_map(|text| text.split_whitespace());
    let links: Vec<&str> = words.filter(|word| word.starts_with(public_url)).collect();
    assert_eq!(links.len(), 1, "{texts:#?}");
    let link = Url::parse(links[0]).unwrap();
    assert_eq!(link.path(), "/link");
    let codes: Vec<_> = link
        .query_pairs()
        .filter(|(name, _)| name == "code")
        .collect();
    assert_eq!(codes.len(), 1);
    codes[0].1.to_string()
}

/// What was sent: name, email and language.
fn requested(provisioner: &RecordingProvisioner) -> Vec<[Option<String>; 3]> {
    let requests = provisioner.sent.get().into_iter();
    requests
        .map(|request| [request.name, Some(request.email), request.locale])
        .collect()
}

fn account(name: &str, email: &str, locale: &str) -> [Option<String>; 3] {
    [name, email, locale].map(|value| Some(value.to_owned()))
}

#[tokio::test]
async fn consent_in_a_dm_sends_only_name_email_and_language() {
    let (bot, provisioner) = with_accounts(CONSOLE).await;
    let leo = bot.person("Leo").await;
    bot.discord.speaks(leo.id, "pt-BR");
    let dm = bot.dm(&leo);
    dm.say(INTRODUCTION).await; // Name, date of birth, phone, address, wallet and email.
    let here = bot.channel(GENERAL, &leo);

    let asked = here.slash("account create", json!({})).await;

    let (direct, public): (Vec<&Sent>, Vec<&Sent>) = asked
        .sent
        .iter()
        .partition(|sent| bot.discord.is_direct(sent.channel_id));
    let ([consent], [note]) = (&direct[..], &public[..]) else {
        panic!("{:#?}", asked.sent)
    };
    assert!(note.ephemeral && note.text().contains("mensagem direta"));
    for shown in [
        "• Nome: Leonardo Moreira dos Anjos",
        &format!("• Email: {EMAIL}"),
        "• Idioma: português",
        "**não** é apagada",
        "convite",
    ] {
        assert!(
            consent.text().contains(shown),
            "{shown}: {}",
            consent.text()
        );
    }
    assert_eq!(consent.labels(), ["Confirmar", "Cancelar"]);
    assert!(
        requested(&provisioner).is_empty(),
        "nothing is sent before Confirm"
    );

    let ana = bot.person("Ana").await;
    let refused = bot.dm(&ana).press(consent, "Confirmar").await;
    assert!(requested(&provisioner).is_empty());
    refused.assert_says(&["Só quem pediu"]);

    let confirmed = dm.press(consent, "Confirmar").await;

    let leos = account("Leonardo Moreira dos Anjos", EMAIL, "pt-BR");
    assert_eq!(requested(&provisioner), [leos]);
    let reply = confirmed.with_buttons();
    let sent = "Se este endereço ainda não tiver uma conta CyberdyneAuth";
    assert!(reply.text().starts_with(sent), "{}", reply.text());
    let hashed = sqlx::query_scalar("SELECT email_hmac FROM account_consent");
    let hashed: Vec<Vec<u8>> = hashed.fetch_all(bot.pool()).await.unwrap();
    assert_eq!(hashed, [email_hmac(PROVISIONING_KEY.as_bytes(), EMAIL)]);

    let linked = dm.press(reply, "Vincular minha conta").await;
    let code = link_code(&linked.sent, CONSOLE);
    let stored = sqlx::query_scalar("SELECT code_sha256 FROM account_link_code");
    let stored: Vec<Vec<u8>> = stored.fetch_all(bot.pool()).await.unwrap();
    assert_eq!(stored, [code_digest(&code)]);
    assert!(!bot.log().contains(&code), "the code is in the log");

    let again = here.slash("account create", json!({})).await;
    again.assert_says(&["Pode pedir de novo"]);
    assert_eq!(
        requested(&provisioner).len(),
        1,
        "a second request within a day sends nothing"
    );
    assert_eq!(bot.web.refused.get(), [""; 0]);
}

#[tokio::test]
async fn without_an_email_the_address_is_typed_and_not_saved() {
    let (bot, provisioner) = with_accounts(CONSOLE).await;
    let bia = bot.person("Bia").await;
    let dm = bot.dm(&bia);

    let asked = dm.slash("account create", json!({})).await;

    let prompt = asked.only();
    assert!(prompt.text().contains("I don't have one saved for you"));
    let form = dm.press(prompt, "Enter email").await;
    let wrong = dm.submit(form.form(), "not an address").await;
    wrong.assert_says(&["doesn't look like an email address"]);

    let form = dm.press(prompt, "Enter email").await;
    let shown = dm.submit(form.form(), "bia@example.com").await;
    let consent = shown.only();
    shown.assert_says(&[
        "• Email: bia@example.com",
        "• Name: Bia",
        "• Language: English",
    ]);

    let cancelled = dm.press(consent, "Cancel").await;
    cancelled.assert_says(&["Nothing was sent"]);
    assert!(requested(&provisioner).is_empty());

    let form = dm.press(prompt, "Enter email").await;
    let shown = dm.submit(form.form(), "bia@example.com").await;
    dm.press(shown.only(), "Confirm").await;

    assert_eq!(
        requested(&provisioner),
        [account("Bia", "bia@example.com", "en")]
    );
    assert!(
        bot.fact_rows(&bia).await.is_empty(),
        "a typed address is not saved as a fact"
    );
}
