//! What the assistant says about personal facts, in the language asked in.
//!
//! These replies are fixed text, not model output, so the rule that an answer is written in the
//! question's language is applied here by hand. English is the fallback for anything `detect` cannot
//! place.
use crate::{
    app::{
        currency::{currency_name, supported_list},
        facts::{DIRECT_ONLY_KINDS, FactResult},
        language::Language,
        routing::{AGE, WHERE_YOURE_FROM},
        wording::{Reads, say},
    },
    domain::{chain::suffix_list, currency::USD},
    ports::{
        facts::{
            FactKind, FactRejection, InvalidFact, MAX_FULL_NAME_CHARS, MAX_HOME_ADDRESS_CHARS,
            MAX_PREFERRED_NAME_CHARS, MAX_WALLETS_PER_KIND, PersonalFact, PersonalFacts,
        },
        privacy::HeldKey,
    },
};

// --- naming a fact --------------------------------------------------------

pub fn label(kind: FactKind, language: Language) -> &'static str {
    let (english, portuguese) = match kind {
        FactKind::PreferredName => ("preferred name", "nome preferido"),
        FactKind::Email => ("email address", "e-mail"),
        FactKind::PreferredLanguage => ("preferred language", "idioma preferido"),
        FactKind::Phone => ("phone number", "telefone"),
        FactKind::EthWallet => ("Ethereum wallet", "carteira Ethereum"),
        FactKind::BtcWallet => ("Bitcoin wallet", "carteira Bitcoin"),
        FactKind::FullName => ("full name", "nome completo"),
        FactKind::HomeAddress => ("home address", "endereço"),
        FactKind::BirthDate => ("birth date", "data de nascimento"),
        FactKind::PreferredCurrency => ("preferred currency", "moeda preferida"),
    };
    if language.portuguese() {
        portuguese
    } else {
        english
    }
}

/// "your phone number" / "seu endereço" / "sua data de nascimento".
pub fn possessive(kind: FactKind, language: Language) -> String {
    let name = label(kind, language);
    let your = if !language.portuguese() {
        "your"
    } else if is_feminine(kind) {
        "sua"
    } else {
        "seu"
    };
    format!("{your} {name}")
}

/// The gender of the Portuguese label.
fn is_feminine(kind: FactKind) -> bool {
    kind.is_multi_valued() || matches!(kind, FactKind::BirthDate | FactKind::PreferredCurrency)
}

/// "your Ethereum wallets" / "suas carteiras Ethereum", for the kinds held several at a time.
fn possessive_plural(kind: FactKind, language: Language) -> String {
    let chain = if kind == FactKind::BtcWallet {
        "Bitcoin"
    } else {
        "Ethereum"
    };
    say!(language, "your {chain} wallets", "suas carteiras {chain}")
}

/// With a capital first letter. The rest is left alone: "Carteira Ethereum".
fn capital(name: &str) -> String {
    let mut chars = name.chars();
    let first = chars.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(chars).collect()
}

fn is_direct_only(kind: FactKind) -> bool {
    DIRECT_ONLY_KINDS.contains(&kind)
}

// --- what can be remembered, and refusals ---------------------------------

pub fn rememberable(language: Language) -> String {
    say!(
        language,
        "I can remember these about you, if you tell me yourself:\n\
         - your full name (`my name is Leonardo Moreira`)\n\
         - the name you'd like me to call you (`call me Leo`)\n\
         - your email address (`my email is ...`)\n\
         - your phone number (`my phone is ...`)\n\
         - your home address (`I live in ...`)\n\
         - your birth date (`I was born on 17/07/1990`)\n\
         - the language you'd like answers in (`reply to me in Portuguese`)\n\
         - a currency to see money in besides US dollars (`my currency is euro`)\n\
         - your Ethereum wallets, up to 5 (`my wallet is 0x...`), and your Bitcoin wallets \
         (`my btc wallet is ...`)\n\
         You can tell me several at once. Ask `what do you know about me?` to see them, `forget my \
         email` to delete one, or `forget my wallet 0x...` to delete one wallet. Once I have your \
         wallets, `what's my portfolio?` sums them.\n\
         Your email, phone, address, birth date and wallets I only ever show you, in a direct \
         message.",
        "Posso guardar estas informações sobre você, se você mesmo me disser:\n\
         - seu nome completo (`meu nome é Leonardo Moreira`)\n\
         - como quer ser chamado (`pode me chamar de Leo`)\n\
         - seu e-mail (`meu email é ...`)\n\
         - seu telefone (`meu telefone é ...`)\n\
         - seu endereço (`moro em ...`)\n\
         - sua data de nascimento (`nasci em 17/07/1990`)\n\
         - o idioma das respostas (`responda em português`)\n\
         - uma moeda para ver valores além do dólar (`prefiro ver em reais`)\n\
         - suas carteiras Ethereum, até 5 (`minha carteira é 0x...`), e suas carteiras Bitcoin \
         (`minha carteira btc é ...`)\n\
         Pode me dizer várias de uma vez. Pergunte `o que você sabe sobre mim?` para vê-las, \
         `esqueça meu email` para apagar uma, ou `esqueça minha carteira 0x...` para apagar uma \
         carteira. Com suas carteiras salvas, `qual o meu portfólio?` soma todas.\n\
         Seu e-mail, telefone, endereço, data de nascimento e carteiras eu só mostro para você, \
         em mensagem direta.",
    )
}

pub fn unsupported(language: Language) -> String {
    say!(language, "I haven't saved that. ", "Não guardei isso. ") + &rememberable(language)
}

pub fn about_someone_else(language: Language) -> String {
    say!(
        language,
        "I only remember what people tell me about themselves, so I haven't saved that. They can \
         tell me directly.",
        "Só guardo o que as pessoas me contam sobre elas mesmas, então não guardei isso. A pessoa \
         pode me dizer diretamente.",
    )
}

pub fn others_refused(language: Language) -> String {
    say!(
        language,
        "I don't share anything people have told me about themselves, and I can't say whether \
         they have. Ask them directly.",
        "Não compartilho nada que as pessoas me contaram sobre elas, nem posso dizer se contaram. \
         Pergunte diretamente a elas.",
    )
}

/// Said by a deployment that keeps no facts.
pub fn unavailable(language: Language) -> String {
    say!(
        language,
        "I can't remember personal details on this deployment.",
        "Não consigo guardar dados pessoais nesta instalação.",
    )
}

/// Said to somebody who opted out.
fn not_stored(language: Language) -> String {
    say!(
        language,
        "I didn't save that: you've opted out, so I don't keep personal details for you.",
        "Não guardei: você optou por sair, então não guardo dados pessoais seus.",
    )
}

pub fn email_channel_note(language: Language) -> String {
    say!(
        language,
        "-# I only show an email address in a direct message to its owner.",
        "-# Só mostro um e-mail em mensagem direta para o próprio dono.",
    )
}

/// Why a value was refused, without repeating it.
pub fn rejection_reason(kind: FactKind, reason: FactRejection, language: Language) -> String {
    match reason {
        FactRejection::Empty => say!(language, "it was empty", "estava vazio"),
        FactRejection::TooLong => too_long(kind, language),
        FactRejection::Malformed => malformed(kind, language),
        FactRejection::DisallowedCharacters => say!(
            language,
            "it can only use letters, numbers, spaces and simple punctuation",
            "só pode ter letras, números, espaços e pontuação simples",
        ),
        FactRejection::TooMany => say!(
            language,
            "you already have {MAX_WALLETS_PER_KIND} saved - forget one first (`forget my wallet \
             0x...`)",
            "você já tem {MAX_WALLETS_PER_KIND} salvas - esqueça uma antes (`esqueça minha \
             carteira 0x...`)",
        ),
    }
}

fn too_long(kind: FactKind, language: Language) -> String {
    let reason = say!(language, "it's too long", "é longo demais");
    let limit = match kind {
        FactKind::PreferredName => MAX_PREFERRED_NAME_CHARS,
        FactKind::FullName => MAX_FULL_NAME_CHARS,
        FactKind::HomeAddress => MAX_HOME_ADDRESS_CHARS,
        _ => return reason,
    };
    reason
        + &say!(
            language,
            " (at most {limit} characters)",
            " (no máximo {limit} caracteres)",
        )
}

fn malformed(kind: FactKind, language: Language) -> String {
    match kind {
        FactKind::Email => say!(
            language,
            "it isn't a well-formed email address",
            "não é um e-mail válido",
        ),
        FactKind::Phone => say!(
            language,
            "it doesn't look like a phone number",
            "não parece um número de telefone",
        ),
        FactKind::EthWallet => say!(
            language,
            "it isn't a well-formed address - I expect `0x` and 40 hex characters",
            "não é um endereço válido - espero `0x` e 40 caracteres hexadecimais",
        ),
        FactKind::BtcWallet => say!(
            language,
            "it isn't a well-formed Bitcoin address - I expect one starting `1`, `3` or `bc1`",
            "não é um endereço Bitcoin válido - espero um começando com `1`, `3` ou `bc1`",
        ),
        FactKind::BirthDate => say!(
            language,
            "it isn't a past date I can read - try `17/07/1990` or `1990-07-17`",
            "não é uma data passada que eu consiga ler - tente `17/07/1990` ou `1990-07-17`",
        ),
        FactKind::PreferredCurrency => {
            let supported = supported_list();
            say!(
                language,
                "it isn't a currency I can convert to - I support {supported}",
                "não é uma moeda para a qual eu consiga converter - aceito {supported}",
            )
        }
        FactKind::PreferredName
        | FactKind::FullName
        | FactKind::PreferredLanguage
        | FactKind::HomeAddress => say!(
            language,
            "it isn't the right shape",
            "não está no formato certo",
        ),
    }
}

// --- setting --------------------------------------------------------------

/// What the person is told after asking to set a fact.
///
/// Every stored fact is confirmed back, so a misrecognised "call me ..." is visible the moment it
/// happens. A refused value is never repeated: an almost-email is still personal data.
pub fn fact_set_reply(result: &FactResult, direct: bool, language: Language) -> String {
    match result {
        FactResult::Stored(fact) => stored_reply(fact, direct, language),
        FactResult::NotStored(_) => not_stored(language),
        FactResult::Rejected(InvalidFact { kind, reason }) => {
            let fact = possessive(*kind, language);
            let reason = rejection_reason(*kind, *reason, language);
            say!(
                language,
                "I didn't save that as {fact}: {reason}.",
                "Não salvei isso como {fact}: {reason}.",
            )
        }
    }
}

fn stored_reply(fact: &PersonalFact, direct: bool, language: Language) -> String {
    let value = fact.value();
    match fact.kind() {
        FactKind::PreferredName => say!(
            language,
            "Got it, I'll call you **{value}**.",
            "Certo, vou te chamar de **{value}**.",
        ),
        FactKind::FullName => say!(
            language,
            "Got it, your full name is **{value}**.",
            "Certo, seu nome completo é **{value}**.",
        ),
        FactKind::PreferredLanguage => say!(
            language,
            "Got it, I'll answer you in **{value}**.",
            "Certo, vou te responder em **{value}**.",
        ),
        FactKind::PreferredCurrency if value == USD => say!(
            language,
            "Got it, I'll show amounts in US dollars only.",
            "Certo, vou mostrar os valores só em dólar.",
        ),
        FactKind::PreferredCurrency => {
            let name = shown_value(fact.kind(), value, language);
            say!(
                language,
                "Got it, I'll show amounts in US dollars and also in **{name}**.",
                "Certo, vou mostrar os valores em dólar e também em **{name}**.",
            )
        }
        // Named by its own label, and confirmed without the value in a channel.
        kind => {
            let name = possessive(kind, language);
            if direct {
                say!(
                    language,
                    "Got it, I've saved {name} as `{value}`. I only show it to you, in a direct \
                     message.",
                    "Certo, salvei {name} como `{value}`. Só mostro para você, em mensagem \
                     direta.",
                )
            } else {
                say!(
                    language,
                    "Got it, I've saved {name}. I only show it to you in a direct message, so I \
                     won't repeat it here.",
                    "Certo, salvei {name}. Só mostro em mensagem direta para você, então não vou \
                     repetir aqui.",
                )
            }
        }
    }
}

/// One reply for an introduction: what was saved, what was not, and why.
///
/// Values follow the same rule as a single fact: shown back in a direct message, withheld in a
/// channel for the kinds only ever shown to their owner, and never repeated when refused.
pub fn facts_set_reply(
    results: &[FactResult],
    not_kept: &[&str],
    direct: bool,
    language: Language,
) -> String {
    if results
        .iter()
        .any(|result| matches!(result, FactResult::NotStored(_)))
    {
        return not_stored(language);
    }
    let born = results.iter().any(
        |result| matches!(result, FactResult::Stored(fact) if fact.kind() == FactKind::BirthDate),
    );
    let mut lines = vec![say!(
        language,
        "Here's what I saved:",
        "Aqui está o que salvei:"
    )];
    lines.extend(results.iter().map(|r| result_line(r, direct, language)));
    lines.extend(not_kept.iter().map(|k| not_kept_line(k, born, language)));
    lines.join("\n")
}

fn result_line(result: &FactResult, direct: bool, language: Language) -> String {
    let named = |kind| capital(label(kind, language));
    match result {
        FactResult::Rejected(InvalidFact { kind, reason }) => {
            let name = named(*kind);
            let reason = rejection_reason(*kind, *reason, language);
            say!(
                language,
                "✗ {name}: not saved, {reason}",
                "✗ {name}: não salvo, {reason}"
            )
        }
        FactResult::Stored(fact) if direct || !is_direct_only(fact.kind()) => {
            format!("✓ {}", named_value(fact.kind(), fact.value(), language))
        }
        FactResult::Stored(fact) => {
            let name = named(fact.kind());
            say!(
                language,
                "✓ {name}: saved (shown only in a direct message)",
                "✓ {name}: salvo (mostrado só em mensagem direta)",
            )
        }
        // Answered for the whole introduction before any line is written.
        FactResult::NotStored(_) => not_stored(language),
    }
}

/// What was said but not kept. An age said alongside a birth date is explained by it: keeping both
/// would let them disagree next birthday.
fn not_kept_line(kept: &str, born: bool, language: Language) -> String {
    let name = match kept {
        AGE => say!(language, "Age", "Idade"),
        WHERE_YOURE_FROM => say!(language, "Where you're from", "De onde você é"),
        other => capital(&other.to_lowercase()),
    };
    if kept == AGE && born {
        return say!(
            language,
            "✗ {name}: not kept, it follows from your birth date",
            "✗ {name}: não guardo, ela vem da sua data de nascimento",
        );
    }
    say!(
        language,
        "✗ {name}: I don't keep that",
        "✗ {name}: não guardo isso"
    )
}

// --- showing --------------------------------------------------------------

const MONTHS: [(&str, &str); 12] = [
    ("January", "janeiro"),
    ("February", "fevereiro"),
    ("March", "março"),
    ("April", "abril"),
    ("May", "maio"),
    ("June", "junho"),
    ("July", "julho"),
    ("August", "agosto"),
    ("September", "setembro"),
    ("October", "outubro"),
    ("November", "novembro"),
    ("December", "dezembro"),
];

/// A stored value as it reads to its owner: a birth date spelled out, since "1990-07-17" and
/// "07/17" both read wrongly to somebody, and a currency named as well as coded.
pub fn shown_value(kind: FactKind, value: &str, language: Language) -> String {
    let spelled = match kind {
        FactKind::PreferredCurrency => currency_name(value, language),
        FactKind::BirthDate => spelled_date(value, language),
        _ => None,
    };
    spelled.unwrap_or_else(|| value.to_owned())
}

fn spelled_date(iso: &str, language: Language) -> Option<String> {
    let mut parts = iso.split('-').map(|part| part.parse::<usize>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let (english, portuguese) = MONTHS.get(month.checked_sub(1)?)?;
    Some(say!(
        language,
        "{day} {english} {year}",
        "{day} de {portuguese} de {year}"
    ))
}

fn named_value(kind: FactKind, value: &str, language: Language) -> String {
    let name = capital(label(kind, language));
    // Values were validated to carry no markdown, so they are safe to embolden; an email goes in
    // code so its underscores are not read as emphasis.
    if kind == FactKind::Email {
        format!("{name}: `{value}`")
    } else {
        format!("{name}: **{}**", shown_value(kind, value, language))
    }
}

pub fn shown_line(kind: FactKind, value: &str, language: Language) -> String {
    format!("• {}", named_value(kind, value, language))
}

/// The person's own facts, as they may be shown where they asked.
///
/// `facts` has already been through `visible_facts`, so a channel reply has no email to show. The
/// wording must not let "not shown here" read as "not stored": the channel version never says there
/// is nothing.
///
/// `key` is the CyberWealth key held, listed by its last four characters in a direct message only:
/// a channel listing never mentions one.
pub fn facts_shown_reply(
    facts: &PersonalFacts,
    direct: bool,
    language: Language,
    key: Option<&HeldKey>,
) -> String {
    let shown = facts.facts.iter().map(|stored| &stored.fact);
    let mut lines: Vec<_> = shown
        .map(|fact| shown_line(fact.kind(), fact.value(), language))
        .collect();
    if direct {
        lines.extend(key.map(|held| key_line(held, language)));
        if lines.is_empty() {
            let nothing = say!(
                language,
                "You haven't asked me to remember anything about you.\n\n",
                "Você ainda não me pediu para guardar nada sobre você.\n\n",
            );
            return nothing + &rememberable(language);
        }
    }
    let head = if direct {
        say!(
            language,
            "Here's what you've asked me to remember:",
            "Aqui está o que você me pediu para guardar:",
        )
    } else if lines.is_empty() {
        say!(
            language,
            "I have no preferred name, language or currency saved for you.",
            "Não tenho nome preferido, idioma nem moeda salvos para você.",
        )
    } else {
        say!(
            language,
            "Here's what I can show you here:",
            "Aqui está o que posso mostrar aqui:",
        )
    };
    lines.insert(0, head);
    if !direct {
        lines.push(email_channel_note(language));
    }
    lines.join("\n")
}

fn direct_only(name: &str, language: Language) -> String {
    say!(
        language,
        "I only show {name} in a direct message. Ask me there.",
        "Só mostro {name} em mensagem direta. Me pergunte lá.",
    )
}

/// One question ("what's my phone?") answered with that fact alone.
pub fn fact_shown_reply(
    facts: &PersonalFacts,
    direct: bool,
    language: Language,
    kind: FactKind,
) -> String {
    // In a channel a direct-only kind gets the same words whether or not it is stored: anything
    // else would tell the room it exists.
    if !direct && is_direct_only(kind) {
        return direct_only(&possessive(kind, language), language);
    }
    let held = facts.values(kind);
    if !held.is_empty() {
        let lines: Vec<_> = held.iter().map(|v| shown_line(kind, v, language)).collect();
        return lines.join("\n");
    }
    // "What's my name?" with no full name saved: the name they gave is the answer, not "you
    // haven't told me".
    if kind == FactKind::FullName
        && let Some(name) = facts.get(FactKind::PreferredName)
    {
        return shown_line(FactKind::PreferredName, name, language);
    }
    if kind == FactKind::PreferredCurrency {
        // Not "you haven't told me": how to tell it is the useful part.
        return say!(
            language,
            "I don't have a preferred currency saved for you. Say `my currency is the euro` and \
             I'll show amounts in it too.",
            "Não tenho uma moeda preferida salva para você. Diga `minha moeda é o real` e eu \
             mostro os valores também nela.",
        );
    }
    let name = possessive(kind, language);
    say!(
        language,
        "You haven't told me {name}.",
        "Você ainda não me disse {name}."
    )
}

// --- the CyberWealth key --------------------------------------------------
//
// Listed and forgotten beside the facts, and not a `FactKind`: it lives sealed in its own store, and
// is only ever named by its last four characters.

fn your_key(language: Language) -> String {
    say!(language, "your CyberWealth key", "sua chave do CyberWealth")
}

/// "• CyberWealth key: `…Nd4k`": the last four characters, never more.
pub fn key_line(held: &HeldKey, language: Language) -> String {
    let last4 = &held.last4;
    say!(
        language,
        "• CyberWealth key: `…{last4}`",
        "• Chave do CyberWealth: `…{last4}`"
    )
}

/// "What's my CyberWealth key?". In a channel the same words whether or not one is held, like every
/// fact shown only in a direct message.
pub fn key_shown_reply(held: Option<&HeldKey>, direct: bool, language: Language) -> String {
    if !direct {
        return direct_only(&your_key(language), language);
    }
    match held {
        Some(held) => key_line(held, language),
        None => say!(
            language,
            "I don't have a CyberWealth key saved for you. Send it to me here (`cwk_live_...`) or \
             use `/connect`.",
            "Não tenho uma chave do CyberWealth salva para você. Me mande ela aqui \
             (`cwk_live_...`) ou use `/connect`.",
        ),
    }
}

/// The same words whether or not a key was held, as for a fact.
pub fn key_forgotten_reply(language: Language) -> String {
    say!(
        language,
        "Done. I don't have a CyberWealth key for you any more.",
        "Pronto. Não tenho mais sua chave do CyberWealth.",
    )
}

// --- forgetting -----------------------------------------------------------

/// Asked, not guessed, when "forget my wallet" could mean any of several: each one forgotten also
/// deletes the alerts that rely on it.
pub fn forget_which_reply(saved: &[String], language: Language) -> String {
    let wallets = suffix_list(saved);
    say!(
        language,
        "You have several wallets saved ({wallets}). Which one should I forget? Say it again with \
         its last four characters, or with the address.",
        "Você tem várias carteiras salvas ({wallets}). Qual delas devo esquecer? Diga de novo com \
         os quatro últimos caracteres dela, ou com o endereço.",
    )
}

/// What a request to forget covered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forgotten {
    Everything,
    AllWallets,
    /// Every value of one kind.
    Kind(FactKind),
    /// One value among several of a kind.
    OneOf(FactKind),
}

/// The same words whether or not there was anything to delete.
///
/// In a channel, "you had no email saved" would tell the room something; and the person's goal, that
/// it is gone, holds either way. A wallet named by its address is not repeated back: the reply may be
/// in a channel.
pub fn fact_forgotten_reply(forgotten: Forgotten, language: Language) -> String {
    match forgotten {
        Forgotten::Everything => say!(
            language,
            "Done. I don't have any personal details saved for you any more. `/privacy` shows \
             everything else I hold about you.",
            "Pronto. Não tenho mais nenhum dado pessoal seu guardado. `/privacy` mostra tudo o \
             mais que eu guardo sobre você.",
        ),
        Forgotten::AllWallets => say!(
            language,
            "Done. I don't have any of your wallets any more.",
            "Pronto. Não tenho mais nenhuma das suas carteiras.",
        ),
        Forgotten::OneOf(kind) if kind.is_multi_valued() => {
            let name = label(kind, language);
            say!(
                language,
                "Done. If that {name} was saved, it isn't any more.",
                "Pronto. Se essa {name} estava salva, não está mais.",
            )
        }
        Forgotten::Kind(kind) if kind.is_multi_valued() => {
            let name = possessive_plural(kind, language);
            say!(
                language,
                "Done. I don't have {name} any more.",
                "Pronto. Não tenho mais {name}."
            )
        }
        Forgotten::Kind(kind) | Forgotten::OneOf(kind) => {
            let (name, yours) = (label(kind, language), possessive(kind, language));
            say!(
                language,
                "Done. I don't have a {name} for you any more.",
                "Pronto. Não tenho mais {yours}.",
            )
        }
    }
}
