//! Consent in Discord, a link on the web, the user area, and delete everything.
//!
//! Both processes as they are deployed, over one database. Leo consents in a direct message and gets a
//! link. He follows it in a browser and signs in with the verified email he consented to, which links
//! his account. The bot tells him so with [Unlink]. The user area shows his own data, and deleting
//! everything there, after a fresh sign-in, erases it, ends the link and the session, and says that the
//! CyberdyneAuth account is not deleted.
use chrono::Utc;
use serde_json::json;

use crate::{
    account_consent::{link_code, with_accounts},
    browser::{Browser, CSRF},
    harness::{E2EBot, Person, Turn, console::Console, process::PROVISIONING_KEY},
    richer_facts::{EMAIL, INTRODUCTION},
};

const PUBLIC_URL: &str = "https://admin.e2e.test";

async fn both() -> (E2EBot, Console) {
    let (bot, _) = with_accounts(PUBLIC_URL).await;
    // The admin process reads the real clock and the code lives 15 minutes of the bot's, so both start
    // from now.
    bot.clock.set(Utc::now());
    let accounts = [
        ("ACCOUNT_PROVISIONING_ENABLED", "true"),
        ("PROVISIONING_EMAIL_KEY", PROVISIONING_KEY),
    ];
    let console = Console::start(bot.database(), PUBLIC_URL, &accounts, bot.web.clone()).await;
    console.issuer.add("leo-sub", EMAIL, Some(&[]));
    bot.idle_again().await;
    (bot, console)
}

/// Leo consents in a direct message and asks for his link. Returns its code.
async fn ask_for_a_link(bot: &E2EBot, leo: &Person) -> String {
    let dm = bot.dm(leo);
    dm.say(INTRODUCTION).await;
    let consent = dm.slash("account create", json!({})).await;
    let confirmed = dm.press(consent.only(), "Confirm").await;
    let linked = dm.press(confirmed.with_buttons(), "Link my account").await;
    link_code(&linked.sent, PUBLIC_URL)
}

/// The page names the Discord account, and only its form starts the sign-in.
async fn follow_the_link(console: &Console, browser: &Browser, code: &str) -> String {
    let page = browser.get(&format!("/link?code={code}")).send().await;
    assert_eq!(page.status, 200, "{}", page.text);
    assert!(page.text.contains("Discord user"));
    let confirm = browser
        .post("/link")
        .form(&[("code", code)])
        .header(("Origin", PUBLIC_URL));
    let started = confirm.send().await;
    assert_eq!(started.status, 303, "{}", started.text);
    console
        .come_back(browser, started.location(), "leo-sub")
        .await
}

/// One pass of the loop that tells people about new links.
async fn announce(bot: &E2EBot) -> Turn {
    bot.idle_again().await;
    let notices = bot.process.sweeps.link_notices.as_ref().unwrap();
    bot.turn(async {
        notices.announce().await.unwrap();
    })
    .await
}

async fn count(bot: &E2EBot, from: &'static str) -> i64 {
    sqlx::query_scalar(from)
        .fetch_one(bot.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn consent_link_user_area_and_delete_everything() {
    let (bot, console) = both().await;
    let leo = bot.person("Leo").await;
    let code = ask_for_a_link(&bot, &leo).await;
    let browser = console.browser();

    let landed = follow_the_link(&console, &browser, &code).await;
    assert_eq!(landed, format!("{PUBLIC_URL}/#/me"));
    let prompt = console
        .issuer
        .with(|state| state.authorizations.last().unwrap()["prompt"].clone());
    assert_eq!(prompt, "login");

    let told = announce(&bot).await;
    told.assert_says(&[r"l\*\*\*@example.com", "Not you?"]);
    assert_eq!(told.only().labels(), ["Unlink"]);
    assert!(announce(&bot).await.sent.is_empty(), "announced once");

    let session = browser.get("/me/session").send().await.json();
    assert_eq!(session["linked"], true);
    assert!(
        session["discord"]
            .as_str()
            .unwrap()
            .contains("Discord user")
    );
    let privacy = browser.get("/me/privacy").send().await;
    assert_eq!(privacy.status, 200, "{}", privacy.text);
    let facts = privacy.json()["facts"].as_array().unwrap().clone();
    let email = facts.iter().find(|fact| fact["kind"] == "email").unwrap();
    assert_eq!(email["value"], EMAIL);
    assert_eq!(browser.get("/api/status").send().await.status, 401);

    let suggest = browser
        .post("/me/feature-requests")
        .json(&json!({"text": "a dark mode"}));
    let suggested = suggest.header(CSRF).send().await;
    assert_eq!(suggested.status, 201, "{}", suggested.text);
    let mine = browser.get("/me/feature-requests").send().await.json();
    let texts: Vec<_> = mine
        .as_array()
        .unwrap()
        .iter()
        .map(|one| &one["text"])
        .collect();
    assert_eq!(texts, ["a dark mode"]);

    let erase = json!({"mode": "erase", "confirm": "DELETE"});
    let stale = browser
        .post("/me/erase")
        .json(&erase)
        .header(CSRF)
        .send()
        .await;
    assert_eq!(stale.status, 403, "{}", stale.text);
    console
        .sign_in(&browser, "/auth/user/fresh", "leo-sub")
        .await;
    let erased = browser
        .post("/me/erase")
        .json(&erase)
        .header(CSRF)
        .send()
        .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert!(
        erased.json()["identity_account"]
            .as_str()
            .unwrap()
            .contains("not deleted")
    );
    assert_eq!(browser.get("/me/privacy").send().await.status, 401);

    for from in [
        "SELECT count(*) FROM person_account_link",
        "SELECT count(*) FROM user_session WHERE revoked_at IS NULL",
        "SELECT count(*) FROM person_fact",
        "SELECT count(*) FROM feature_request",
        "SELECT count(*) FROM erasure_request WHERE completed_at IS NULL",
    ] {
        assert_eq!(count(&bot, from).await, 0, "{from}");
    }
    let revoked = console.issuer.with(|state| state.revoked.len());
    assert!(
        revoked > 0,
        "the refresh token was not revoked at the issuer"
    );
    assert_eq!(bot.web.refused.get(), [""; 0]);
}

#[tokio::test]
async fn unlink_in_discord_ends_web_access() {
    let (bot, console) = both().await;
    let leo = bot.person("Leo").await;
    let code = ask_for_a_link(&bot, &leo).await;
    let browser = console.browser();
    follow_the_link(&console, &browser, &code).await;
    assert_eq!(browser.get("/me/privacy").send().await.status, 200);
    let told = announce(&bot).await;

    bot.idle_again().await;
    let unlinked = bot.dm(&leo).press(told.only(), "Unlink").await;

    unlinked.assert_says(&["Unlinked"]);
    assert_eq!(browser.get("/me/privacy").send().await.status, 401);
    assert_eq!(
        count(&bot, "SELECT count(*) FROM person_account_link").await,
        0
    );
}
