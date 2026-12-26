//! Requests to forget facts: all of them, one kind, or one wallet of several.
use std::sync::LazyLock;

use super::{
    FactAction, FactIntent,
    grammar::{
        BIRTH_DATE, BTC_SHAPE, BTC_WALLET, CURRENCY, EMAIL, ETH_SHAPE, ETH_WALLET, HOME_ADDRESS,
        KEY, LANGUAGE, MY, MY_ANY, NAME, PHONE, message,
    },
    set::clean_value,
};
use crate::{ports::facts::FactKind, pyregex::Pattern};

const VERB: &str = concat!(
    r"(?:forget|delete|remove|clear|erase|drop|esque[çc]a|esquece|apague|apaga|remova)",
    r"\s+(?:(?:o|a|os|as)\s+)?",
);

/// Every fact at once.
static EVERYTHING: LazyLock<Pattern> = LazyLock::new(|| {
    let facts = r"(?:(?:personal\s+)?(?:facts|details|info|information)|dados(?:\s+pessoais)?)";
    let all_you_know = concat!(
        r"everything\s+you\s+know\s+about\s+me",
        r"|tudo\s+(?:o\s+)?que\s+(?:voc[eê]|vc)\s+sabe\s+sobre\s+mim",
    );
    message(&format!(r"{VERB}(?:{MY_ANY}\s+{facts}|{all_you_know})"))
});

/// The address itself as the value, or a suffix such as "…45e0".
fn wallet_named(shape: &str) -> String {
    format!(r"(?:\s+(?P<value>{shape}\S*?)|\s+(?:…|\.{{2,3}})?[0-9a-f]{{4,8}})?")
}

/// One kind, or one wallet. Bitcoin before Ethereum, as for setting. A wallet may be named by its
/// address, or by its last characters (resolved against the saved ones).
static ONE_KIND: LazyLock<Vec<(FactKind, Pattern)>> = LazyLock::new(|| {
    let kind = |kind, word: &str| (kind, message(&format!(r"{VERB}{MY_ANY}\s+{word}")));
    vec![
        kind(FactKind::Email, EMAIL),
        kind(FactKind::FullName, r"(?:full\s+name|nome\s+completo)"),
        kind(FactKind::PreferredName, NAME),
        kind(FactKind::PreferredLanguage, LANGUAGE),
        kind(FactKind::Phone, PHONE),
        kind(FactKind::HomeAddress, HOME_ADDRESS),
        kind(FactKind::BirthDate, BIRTH_DATE),
        kind(FactKind::PreferredCurrency, CURRENCY),
        kind(
            FactKind::BtcWallet,
            &format!("{BTC_WALLET}{}", wallet_named(BTC_SHAPE)),
        ),
        kind(
            FactKind::EthWallet,
            &format!("{ETH_WALLET}{}", wallet_named(ETH_SHAPE)),
        ),
    ]
});

/// Every wallet, Ethereum and Bitcoin.
static WALLETS: LazyLock<Pattern> = LazyLock::new(|| {
    message(&format!(
        r"{VERB}(?:all\s+(?:of\s+)?|todas\s+(?:as\s+)?)?(?:my|minhas)\s+(?:wall?ets|carteiras|wallet\s+addresses)"
    ))
});

/// "Forget my CyberWealth key": that key alone, never the facts.
static THE_KEY: LazyLock<Pattern> = LazyLock::new(|| message(&format!(r"{VERB}{MY}\s+{KEY}")));

pub(super) fn forget_intent(text: &str) -> Option<FactIntent> {
    if THE_KEY.is_match(text) {
        return Some(FactIntent::new(FactAction::ForgetKey));
    }
    let forget = FactIntent::new(FactAction::Forget);
    if EVERYTHING.is_match(text) {
        return Some(forget);
    }
    if WALLETS.is_match(text) {
        return Some(FactIntent {
            kind: Some(FactKind::EthWallet),
            all_wallets: true,
            ..forget
        });
    }
    ONE_KIND.iter().find_map(|(kind, pattern)| {
        let found = pattern.captures(text)?;
        Some(FactIntent {
            kind: Some(*kind),
            value: found.name("value").map(|v| clean_value(v).to_owned()),
            ..forget.clone()
        })
    })
}
