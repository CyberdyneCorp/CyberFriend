//! Questions about the assistant itself, and about the clock.
//!
//! These must never reach retrieval: the corpus is other people's conversations, and a search for
//! "what can you do" finds whatever somebody once wrote about some *other* tool's features, which
//! the bot then presents as its own.
use std::{collections::BTreeSet, sync::LazyLock};

use super::{
    external::{explicit_web_search, mcp_change_request},
    market::market_question,
    words::contains_any,
};
use crate::{pyregex::Pattern, pytext};

/// Asking for the command list is asking what the assistant does, however long the sentence around
/// it is.
const SELF_DESCRIPTION_PATTERNS: [&str; 28] = [
    "what can you do",
    "what you can do",
    "what do you do",
    "who are you",
    "what are you",
    "how do you work",
    "how can you help",
    "what can i ask",
    "help me use",
    "how do i use you",
    "list of commands",
    "your commands",
    "what commands",
    "o que voce faz",
    "o que você faz",
    "o que voce pode",
    "o que você pode",
    "quem e voce",
    "quem é você",
    "quem e você",
    "como voce funciona",
    "como você funciona",
    "como posso usar",
    "lista de comandos",
    "seus comandos",
    "quais comandos",
    "o que voce consegue",
    "o que você consegue",
];

/// Words that name the *assistant's own* machinery. They are almost never the subject of a team's
/// conversation, so a short question built around them is about the bot.
const CAPABILITY_TERMS: [&str; 25] = [
    "wikipedia",
    "internet",
    "mcp",
    "serpapi",
    "context7",
    "google",
    "web access",
    "internet access",
    "web search",
    "search the web",
    "tools",
    "tool",
    "ferramentas",
    "ferramenta",
    "capabilities",
    "capability",
    "funcionalidades",
    "features",
    "comandos",
    "comando",
    "capacidades",
    "capacidade",
    "funcoes",
    "funções",
    "recursos",
];

/// Machinery that is about the bot on its own when named in a short question.
const STRONG_TERMS: [&str; 4] = ["mcp", "wikipedia", "serpapi", "context7"];

/// Addressing the bot directly.
const ADDRESS_TERMS: [&str; 14] = [
    "you",
    "your",
    "yourself",
    "você",
    "voce",
    "vc",
    "seu",
    "sua",
    "seus",
    "suas",
    "ti",
    "te",
    "cyberfriend",
    "bot",
];

const CAPABILITY_VERBS: [&str; 13] = [
    "can",
    "could",
    "able",
    "have",
    "access",
    "available",
    "use",
    "support",
    "pode",
    "consegue",
    "tem",
    "disponível",
    "disponivel",
];

/// Words that carry no topic. Excluded from the length bound so a polite question is judged by what
/// it asks, not by how it opens.
const GREETINGS: [&str; 19] = [
    "hi", "hey", "hello", "oi", "ola", "olá", "bom", "dia", "boa", "tarde", "noite", "e", "ai",
    "aí", "eai", "please", "por", "favor", "pf",
];

/// Beyond this many words that carry a topic, a question that mentions "tools" is almost always
/// about the team's tools.
const MAX_SIGNIFICANT_WORDS: usize = 12;

static JOINED_O_QUE: LazyLock<Pattern> = LazyLock::new(|| Pattern::new(r"\boque\b"));

/// Whether this asks what the assistant is or can do.
///
/// Looks for signals rather than phrasings: a short question counts when it names the assistant's
/// own machinery (MCP, Wikipedia, tools), or addresses the assistant while asking about capability.
/// There are always more ways to ask than any list of phrases holds.
pub fn self_description_question(text: &str) -> bool {
    // "Can you search the web for X", "can you add the context7 MCP server" and "can you check BTC"
    // address the bot and name its machinery, and are requests with answers of their own.
    if explicit_web_search(text) || mcp_change_request(text) || market_question(text, &[]).is_some()
    {
        return false;
    }
    let lowered = pytext::collapse(&text.to_lowercase().replace(['?', ','], " "));
    // "oque" is the ordinary way people type "o que", with which the patterns are written.
    let lowered = JOINED_O_QUE.replace_all(&lowered, "o que");
    let words: Vec<_> = pytext::split(&lowered).collect();
    let significant = words.iter().filter(|w| !GREETINGS.contains(w)).count();
    if significant > MAX_SIGNIFICANT_WORDS {
        return false;
    }
    contains_any(&lowered, &SELF_DESCRIPTION_PATTERNS) || names_own_machinery(&lowered, &words)
}

fn names_own_machinery(lowered: &str, words: &[&str]) -> bool {
    let padded = format!(" {lowered} ");
    let names = |terms: &[&str]| terms.iter().any(|t| padded.contains(&format!(" {t} ")));
    if names(&STRONG_TERMS) {
        return true;
    }
    let words: BTreeSet<_> = words.iter().copied().collect();
    let about_the_bot = |w: &&str| words.contains(w);
    names(&CAPABILITY_TERMS)
        && (ADDRESS_TERMS.iter().any(about_the_bot) || CAPABILITY_VERBS.iter().any(about_the_bot))
}

/// Asking what the date or time *is*, and nothing else. Anchored at both ends: "what was decided
/// today" and "what time did the deploy finish" are questions about the corpus that merely contain
/// the word.
static TIME_QUESTION: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\A\s*(?:",
        // English: what is the date / time / day today
        r"(?:what(?:'s|\s+is)?|which)\s+(?:is\s+)?(?:the\s+|today'?s?\s+)*",
        r"(?:date|time|day|day\s+of\s+the\s+week)",
        r"|what\s+day\s+is\s+it",
        r"|what\s+time\s+is\s+it",
        r"|do\s+you\s+know\s+(?:what\s+)?(?:the\s+)?(?:date|time|day)",
        // Portuguese
        r"|que\s+(?:dia|horas?)\s+(?:é|e|s[ãa]o)",
        r"|qual\s+(?:é|e)?\s*(?:a\s+)?(?:data|hora)",
        r"|que\s+dia\s+(?:é|e)\s+hoje",
        r"|qual\s+o\s+dia\s+de\s+hoje",
        r")",
        r"[\s?!.,]*(?:(?:de\s+|of\s+)?(?:hoje|today|now|agora|right\s+now))?[\s?!.,]*\z",
    ))
});

/// Whether this asks the assistant what the date or time is. The corpus cannot answer it.
pub fn time_question(text: &str) -> bool {
    TIME_QUESTION.is_match(text)
}
