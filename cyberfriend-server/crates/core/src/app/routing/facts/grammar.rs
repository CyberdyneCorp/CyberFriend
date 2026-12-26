//! The words the personal-fact patterns are built from, in English and Portuguese.
use std::sync::LazyLock;

use crate::pyregex::Pattern;

pub(super) const POLITE: &str = concat!(
    r"(?:please|pls|por\s+favor|can\s+you|could\s+you|would\s+you|will\s+you|",
    r"pode|voc[eê]\s+pode)",
);
pub(super) const GREETING: &str = r"(?:hey|hi|hello|ok|okay|so|oi|ol[aá])";
pub(super) const REMEMBER: &str = concat!(
    r"(?:remember|note|save|keep\s+in\s+mind|lembr[ae](?:-se)?|anot[ae]|guard[ae]|salv[ae]|",
    r"grave|registr[ae])",
);
/// "Guarde na sua memória que ...": where to keep it, said before what.
const IN_MEMORY: &str = r"(?:\s+(?:n[ae]\s+(?:sua\s+)?mem[oó]ria|in\s+(?:your\s+)?memory))?";
const TRAIL: &str = r"(?:,?\s*(?:please|pls|por\s+favor|thanks|thank\s+you|obrigad[oa]))?[\s.!?]*$";

/// How any of these messages may open: a greeting, a polite form, "remember that".
pub(super) static LEAD: LazyLock<String> = LazyLock::new(|| {
    format!(
        r"^(?:{GREETING}\b[,!.]?\s*)*(?:{POLITE}\b,?\s*)*(?:{REMEMBER}\b{IN_MEMORY}(?:\s+(?:that|que|de\s+que))?[:,]?\s*)?"
    )
});

/// The source of a pattern for the whole message: `body` between the usual opening and closing.
///
/// Anchored on purpose. "Call me Leo" is a request; "why does everyone call me Leo in #general?" is
/// a question.
pub(super) fn whole_message(body: &str) -> String {
    format!("(?i){}{body}{TRAIL}", *LEAD)
}

pub(super) fn message(body: &str) -> Pattern {
    Pattern::new(&whole_message(body))
}

pub(super) const IS: &str = r"(?:is|[ée])";
pub(super) const MY: &str = r"(?:my|meu|minha)";
/// Plural too, for "forget my wallets" and "esqueça minhas carteiras".
pub(super) const MY_ANY: &str = r"(?:my|meu|minha|meus|minhas)";

pub(super) const EMAIL: &str = r"e-?mail(?:\s+address)?";
pub(super) const NAME: &str = r"(?:preferred\s+name|nickname|name|nome(?:\s+preferido)?|apelido)";
pub(super) const LANGUAGE: &str =
    r"(?:preferred\s+language|language|idioma(?:\s+preferido)?|l[ií]ngua)";
pub(super) const PHONE: &str = concat!(
    r"(?:phone(?:\s+number)?|mobile|cell(?:\s*phone)?|whatsapp|",
    r"telefone|celular|n[uú]mero(?:\s+de\s+telefone)?)",
);
/// "Wallet" alone means the Ethereum one: it is the chain this deployment can read balances on.
/// "Walet" is a typo that once left a wallet unsaved.
pub(super) const ETH_WALLET: &str = concat!(
    r"(?:(?:eth(?:ereum)?|evm|base)\s+(?:wall?ets?|address(?:es)?|endere[cç]os?)|",
    r"wall?ets?|carteiras?)",
);
pub(super) const BTC_WALLET: &str = concat!(
    r"(?:(?:btc|bitcoin)\s+(?:wall?ets?|address(?:es)?|endere[cç]os?)|",
    r"(?:carteiras?|wall?ets?)\s+(?:btc|bitcoin))",
);
pub(super) const HOME_ADDRESS: &str = r"(?:(?:home\s+)?address|endere[cç]o(?:\s+residencial)?)";
pub(super) const BIRTH_DATE: &str = concat!(
    r"(?:birth\s*date|date\s+of\s+birth|birthday|data\s+de\s+nascimento|",
    r"anivers[aá]rio)",
);
pub(super) const CURRENCY: &str = r"(?:(?:preferred\s+)?currency|moeda(?:\s+preferida)?)";

pub(super) const ETH_SHAPE: &str = r"0x[0-9a-f]";
pub(super) const BTC_SHAPE: &str = r"(?:bc1|[13])[a-z0-9]{20}";

/// The CyberWealth connected-app key, as people name it. Its value is never matched: a message
/// carrying one is taken by the surface before it can be asked.
pub(super) const KEY: &str = concat!(
    r"(?:cyber\s*wealth\s+(?:api\s+|connected[\s-]app\s+)?key|",
    r"chave(?:\s+de\s+api)?\s+(?:do|da|de|no)\s+cyber\s*wealth|chave\s+cyber\s*wealth)",
);

/// The loose ways of stating a currency are statements only when a currency is named: "uso reais"
/// is a preference, "uso o Discord" is not. "Prefer to see in" is only ever about money, so a code
/// in capitals will do ("prefiro ver em BRL"); "use" is not, so it takes a spoken name: "I use PHP"
/// is a language.
pub(super) const PREFER_IN: &str = concat!(
    r"(?:(?:eu\s+)?(?:prefiro|quero)(?:\s+(?:ver|receber))?",
    r"(?:\s+(?:os\s+)?(?:meus\s+)?(?:valores|pre[cç]os))?\s+em|",
    r"i\s+(?:prefer|want)(?:\s+to\s+see)?(?:\s+(?:my\s+)?(?:prices|values|amounts|figures))?",
    r"\s+in|",
    r"(?:show|give)\s+me\s+(?:prices|values|amounts|figures)\s+in)",
);
pub(super) const I_USE: &str = r"(?:(?:eu\s+)?uso|i\s+use)";
