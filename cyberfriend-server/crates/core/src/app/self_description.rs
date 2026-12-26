//! Answering "what can you do?" from configuration, never from the corpus.
//!
//! The corpus is other people's conversations. Searching it for the assistant's own capabilities
//! finds whatever somebody once wrote about some other tool, and the answer then presents that as
//! fact about itself.
//!
//! So a self-description is assembled from what this deployment is actually running. Every section
//! is shown only where its feature is on, which keeps it honest in the other direction too: a list
//! that promises web search on a deployment without it is the same mistake inverted.
//!
//! Laid out as short sections separated by blank lines, because the Discord adapter splits a long
//! reply at paragraph boundaries: each section stays whole in one message.
use std::{cmp::Reverse, collections::BTreeSet, sync::Arc};

use async_trait::async_trait;

use crate::{
    app::{
        egress::{
            CHAIN_BALANCES_PROVIDER, DEFI_POSITIONS_PROVIDER, MARKET_CRYPTO_PROVIDER,
            MARKET_FX_PROVIDER, MARKET_INDEX_PROVIDER,
        },
        language::{Language, detect},
        reasoning::{
            budgets::Spend,
            contract::{RunAnswerService, RunOutcome, TerminalCause, answered_with},
            features,
        },
        routing::self_description_question,
        tracing_notice::recording_statement,
        wording::{Reads, say},
    },
    domain::identity::Channels,
    ports::answers::{Answer, Question},
    pytext,
};

/// What each market server lets a person ask, in the order they are listed.
///
/// Keyed by server, so a deployment without a SerpApi key, and therefore without the S&P 500, does
/// not promise it.
const MARKET_SERVERS: [(&str, Phrase); 3] = [
    (
        MARKET_CRYPTO_PROVIDER,
        Phrase("Bitcoin and Ether prices", "preços do Bitcoin e do Ether"),
    ),
    (MARKET_INDEX_PROVIDER, Phrase("the S&P 500", "o S&P 500")),
    (
        MARKET_FX_PROVIDER,
        Phrase(
            "currency conversion (daily reference rates)",
            "conversão de moedas (taxas de referência diárias)",
        ),
    ),
];

/// Sources that are "the web", and what to call each one. Grouped because "the web (Wikipedia,
/// Google)" is how a person thinks of them, and a deployment with neither must not claim the web at
/// all.
const WEB_SERVERS: [(&str, &str); 2] = [("wikipedia", "Wikipedia"), ("serpapi", "Google")];

/// Servers described in the crypto section rather than as a lookup.
const CRYPTO_SERVERS: [&str; 2] = [CHAIN_BALANCES_PROVIDER, DEFI_POSITIONS_PROVIDER];

/// What an external source is *for*, rather than what it is called. Anything unlisted falls back to
/// its server name, because an honest identifier beats omitting a capability entirely.
const LOOKUPS: [(&str, Phrase); 1] = [(
    "context7",
    Phrase(
        "library documentation (Context7)",
        "documentação de bibliotecas (Context7)",
    ),
)];

/// The same words in English and in Portuguese.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Phrase(&'static str, &'static str);

impl Phrase {
    fn read_in(self, language: Language) -> &'static str {
        if language.portuguese() {
            self.1
        } else {
            self.0
        }
    }
}

// --- commands -------------------------------------------------------------

/// Where Discord lists a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offered {
    Everywhere,
    /// Registered on the guild alone, so Discord does not list it in a direct message.
    GuildOnly,
    /// Offered in a direct message alone, so Discord does not list it in the server.
    DirectOnly,
}

/// One slash command, and what it does.
///
/// Held here rather than read from the Discord surface because this module must not depend on an
/// adapter; a test asserts that the two are equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    pub english: &'static str,
    pub portuguese: &'static str,
    pub offered: Offered,
}

impl Command {
    const fn new(name: &'static str, english: &'static str, portuguese: &'static str) -> Self {
        Self {
            name,
            english,
            portuguese,
            offered: Offered::Everywhere,
        }
    }

    const fn offered(self, offered: Offered) -> Self {
        Self { offered, ..self }
    }

    pub fn described(&self, language: Language) -> String {
        let text = Phrase(self.english, self.portuguese).read_in(language);
        format!("`/{}` — {text}", self.name)
    }

    fn listed_in(&self, direct_message: bool) -> bool {
        match self.offered {
            Offered::Everywhere => true,
            Offered::GuildOnly => !direct_message,
            Offered::DirectOnly => direct_message,
        }
    }
}

pub const ASK: Command = Command::new(
    "ask",
    "Ask about what's been said",
    "Perguntar sobre o que foi dito",
);
pub const INDEX: Command = Command::new(
    "index",
    "Archive a channel so people who can read it can search it",
    "Arquivar um canal para que quem pode lê-lo possa pesquisá-lo",
)
.offered(Offered::GuildOnly);
pub const UNINDEX: Command = Command::new(
    "unindex",
    "Stop archiving a channel and delete what was archived",
    "Parar de arquivar um canal e apagar o que foi arquivado",
)
.offered(Offered::GuildOnly);
pub const NOTIFICATIONS: Command = Command::new(
    "notifications",
    "Turn direct messages about things asked of you on or off",
    "Ligar ou desligar as mensagens diretas sobre o que pedem a você",
);
pub const FORGET: Command = Command::new(
    "forget",
    "Erase what I remember of our conversation",
    "Apagar o que eu lembro da nossa conversa",
);
pub const RESOLVE: Command = Command::new(
    "resolve",
    "Close or dismiss something I said was asked of you",
    "Fechar ou descartar algo que eu disse que pediram a você",
);
pub const SUGGEST: Command = Command::new(
    "suggest",
    "Suggest something I should learn to do",
    "Sugerir algo que eu deveria aprender a fazer",
);
pub const SUGGESTIONS: Command = Command::new(
    "suggestions",
    "Show your suggestions and their status",
    "Mostrar suas sugestões e o status de cada uma",
);
pub const PRIVACY: Command = Command::new(
    "privacy",
    "See what I hold about you and what I keep",
    "Ver o que eu guardo sobre você e o que eu mantenho",
);
pub const CONNECT: Command = Command::new(
    "connect",
    "Connect your CyberWealth key, so I can answer about your own finances here",
    "Conectar sua chave do CyberWealth, para eu responder sobre as suas finanças aqui",
)
.offered(Offered::DirectOnly);
pub const CHANNELS: Command = Command::new(
    "channels",
    "List the channels I archive that you can read",
    "Listar os canais que eu arquivo e que você pode ler",
);
pub const SCHEDULE_CREATE: Command = Command::new(
    "schedule create",
    "Ask me something on a schedule, between hourly and daily",
    "Me pedir algo de forma agendada, de hora em hora até uma vez por dia",
);
pub const SCHEDULE_LIST: Command = Command::new(
    "schedule list",
    "Show the questions I ask for you, and when each last ran",
    "Mostrar as perguntas que eu faço por você, e quando cada uma rodou pela última vez",
);
pub const SCHEDULE_DELETE: Command = Command::new(
    "schedule delete",
    "Stop one of your scheduled questions",
    "Parar uma das suas perguntas agendadas",
);
pub const ALERT_LIST: Command = Command::new(
    "alert list",
    "Show your alerts (LP range and range edge, Aave health factor, BTC/ETH price)",
    "Mostrar seus alertas (faixa e borda de LP, health factor do Aave, preço de BTC/ETH)",
);
pub const ALERT_DELETE: Command = Command::new(
    "alert delete",
    "Stop one of your alerts",
    "Parar um dos seus alertas",
);

/// Listed only where the feature is on: naming a command Discord will not show is worse than
/// omitting one.
pub const SCHEDULED: [Command; 3] = [SCHEDULE_CREATE, SCHEDULE_LIST, SCHEDULE_DELETE];

/// Listed only where alerts are on. An alert is created by asking and pressing Confirm; these are
/// how somebody sees and stops theirs.
pub const ALERTS: [Command; 2] = [ALERT_LIST, ALERT_DELETE];

/// Commands the bot registers unconditionally. [`NOTIFICATIONS`] is only registered when the feature
/// is on.
pub const ALWAYS_AVAILABLE: [Command; 10] = [
    ASK,
    CHANNELS,
    INDEX,
    UNINDEX,
    FORGET,
    RESOLVE,
    SUGGEST,
    SUGGESTIONS,
    PRIVACY,
    CONNECT,
];

// --- the description ------------------------------------------------------

/// What this deployment runs, as far as describing itself goes.
///
/// Built once from settings and shared by the answer path and the Discord surface, so "what can you
/// do?" and a bare mention can never disagree about what is on. Alerts and scheduled questions are
/// read off `commands`, the one place their switches already decide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// As `server:tool`.
    pub external_tools: Vec<String>,
    pub commands: Vec<Command>,
    /// Whether this process keeps personal facts ("call me Leo").
    pub personal_facts: bool,
    /// Whether asks are extracted, so "what do I need to do?" has rows.
    pub obligations: bool,
    pub voice_questions: bool,
    /// How long questions and answers are recorded; `None` where nothing is traced.
    pub trace_retention_days: Option<i64>,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            external_tools: Vec::new(),
            commands: ALWAYS_AVAILABLE.to_vec(),
            personal_facts: false,
            obligations: true,
            voice_questions: false,
            trace_retention_days: None,
        }
    }
}

// Every quoted example below is sent to its route by a test, so the reply does not suggest a
// question the bot then handles some other way.
impl Capabilities {
    fn servers(&self) -> BTreeSet<&str> {
        let server_of = |tool| str::split_once(tool, ':').map_or(tool, |(server, _)| server);
        self.external_tools.iter().map(|t| server_of(t)).collect()
    }

    fn runs(&self, server: &str) -> bool {
        self.servers().contains(server)
    }

    /// The same capabilities with only the commands Discord lists there: telling somebody to pick
    /// `/index` from a menu that does not have it is the same mistake as listing a command whose
    /// feature is off.
    pub fn offered(&self, direct_message: bool) -> Self {
        let mut offered = self.clone();
        offered.commands.retain(|c| c.listed_in(direct_message));
        offered
    }

    pub fn describe(&self, language: Language, direct_message: bool) -> String {
        let shown = self.offered(direct_message);
        let optional = [
            shown.obligations_section(language),
            shown.facts_section(language),
            shown.crypto_section(language),
            shown.markets_section(language),
            shown.alerts_section(language),
            shown.scheduled_section(language),
            shown.voice_section(language),
            shown.lookups_section(language),
            shown.privacy_section(language),
            shown.commands_section(language),
        ];
        let mut sections = vec![intro(language), conversations(language)];
        sections.extend(optional.into_iter().flatten());
        sections.push(audience(language, direct_message));
        sections.join("\n\n")
    }

    /// English only: the obligation route recognises only English questions, and offering it in
    /// Portuguese would promise a route the question never reaches.
    fn obligations_section(&self, language: Language) -> Option<String> {
        (self.obligations && !language.portuguese()).then(|| {
            "**What's asked of you**\n\
             • `what do I need to do?`\n\
             • `what did people ask me today?`"
                .into()
        })
    }

    fn facts_section(&self, language: Language) -> Option<String> {
        self.personal_facts.then(|| {
            say!(
                language,
                "**About you**\n\
                 • Tell me your name or what to call you, your full name, email, phone, home \
                 address, birth date, preferred language, a currency to see amounts in besides US \
                 dollars, or your ETH and BTC wallets (several of each), and I'll remember it\n\
                 • Several in one message: `call me Leo, my email is leo@example.com`\n\
                 • `what do you know about me?` shows them; `forget my phone` deletes one\n\
                 • Your CyberWealth key, sent in a DM, is listed there too, by its last four \
                 characters: `what's my CyberWealth key?`, `forget my CyberWealth key`\n\
                 Your contact details, address, birth date and wallets are only shown to you, in \
                 a direct message.",
                "**Sobre você**\n\
                 • Me diga seu nome ou como quer ser chamado, seu nome completo, e-mail, \
                 telefone, endereço, data de nascimento, idioma preferido, uma moeda para ver os \
                 valores além do dólar, ou suas carteiras ETH e BTC (várias de cada), e eu \
                 guardo\n\
                 • Várias de uma vez: `pode me chamar de Leo, meu email é leo@exemplo.com`\n\
                 • `o que você sabe sobre mim?` mostra tudo; `esqueça meu telefone` apaga um\n\
                 • Sua chave do CyberWealth, enviada por DM, também aparece lá, pelos quatro \
                 últimos caracteres: `qual é a minha chave do CyberWealth?`, `esqueça minha chave \
                 do CyberWealth`\n\
                 Seus contatos, endereço, data de nascimento e carteiras só são mostrados para \
                 você, numa mensagem direta.",
            )
        })
    }

    fn crypto_section(&self, language: Language) -> Option<String> {
        let mut bullets = Vec::new();
        if self.runs(CHAIN_BALANCES_PROVIDER) {
            bullets.push(say!(
                language,
                "• Balances on Ethereum, Base and Arbitrum: `what's in 0x…?`",
                "• Saldos na Ethereum, Base e Arbitrum: `quanto tem em 0x…?`",
            ));
        }
        if self.runs(DEFI_POSITIONS_PROVIDER) {
            bullets.push(say!(
                language,
                "• Uniswap v3/v4 liquidity positions: `show my Uniswap positions`\n\
                 • Aave supplies, borrows and health factor: `what's my Aave health factor?`\n\
                 • Everything together: `how much do I have in total?`\n\
                 • What a wallet did, up to 30 days: `what did my wallet do this week?`",
                "• Posições de liquidez na Uniswap v3/v4: `mostre minhas posições na Uniswap`\n\
                 • Depósitos, empréstimos e health factor no Aave: `qual o meu health factor no \
                 Aave?`\n\
                 • Tudo junto: `quanto eu tenho no total?`\n\
                 • O que uma carteira fez, até 30 dias: `o que minha carteira fez essa semana?`",
            ));
        }
        if bullets.is_empty() {
            return None;
        }
        let bullets = bullets.join("\n");
        Some(say!(
            language,
            "**Crypto**\n{bullets}\nAsk about an address you type, or about your saved wallets.",
            "**Cripto**\n{bullets}\nPergunte sobre um endereço que você digitar, ou sobre suas \
             carteiras salvas.",
        ))
    }

    fn markets_section(&self, language: Language) -> Option<String> {
        let offered: Vec<_> = MARKET_SERVERS
            .iter()
            .filter(|(server, _)| self.runs(server))
            .map(|(_, what)| what.read_in(language))
            .collect();
        let listed = offered.join(", ");
        let first = listed.chars().next()?;
        let listed = format!("{}{}", first.to_uppercase(), &listed[first.len_utf8()..]);
        // The example asks a price, so it is offered only where prices are.
        let example = if self.runs(MARKET_CRYPTO_PROVIDER) {
            say!(
                language,
                ": `what's the BTC price?`",
                ": `qual o preço do BTC?`"
            )
        } else {
            String::new()
        };
        Some(say!(
            language,
            "**Markets**\n• {listed}{example}\nLive sources only, never a price somebody mentioned \
             in a channel. Each figure says how current it is, and is also shown in your preferred \
             currency when you have told me one (`my currency is euro`). I don't recommend buying, \
             selling or holding anything.",
            "**Mercado**\n• {listed}{example}\nSó fontes ao vivo, nunca um preço que alguém \
             mencionou num canal. Cada número diz o quão atual ele é, e aparece também na sua \
             moeda preferida se você me disser uma (`prefiro ver em reais`); não recomendo \
             comprar, vender nem manter nada.",
        ))
    }

    /// The bullets of `commands` that this deployment has.
    fn command_bullets(&self, commands: &[Command], language: Language) -> Option<String> {
        let present = commands.iter().filter(|c| self.commands.contains(c));
        let lines: Vec<_> = present
            .map(|c| format!("• {}", c.described(language)))
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    fn alerts_section(&self, language: Language) -> Option<String> {
        let commands = self.command_bullets(&ALERTS, language)?;
        Some(say!(
            language,
            "**Alerts**\n\
             • `tell me when my LP goes out of range`\n\
             • `warn me when my LP is within 10% of the range edge`\n\
             • `alert me if my health factor drops below 1.3`\n\
             • `tell me when BTC goes above 100k`\n\
             {commands}\n\
             Ask in words and press Confirm; I send you a direct message when one fires.",
            "**Alertas**\n\
             • `me avisa quando meu LP ficar fora do range`\n\
             • `me avisa quando meu LP estiver a 10% da borda do range`\n\
             • `me avisa se o health factor cair abaixo de 1,3`\n\
             • `avisa quando o BTC passar de 100k`\n\
             {commands}\n\
             Peça com palavras e aperte Confirmar; eu te mando uma mensagem direta quando um \
             disparar.",
        ))
    }

    fn scheduled_section(&self, language: Language) -> Option<String> {
        let commands = self.command_bullets(&SCHEDULED, language)?;
        Some(say!(
            language,
            "**Scheduled questions**\n{commands}",
            "**Perguntas agendadas**\n{commands}",
        ))
    }

    fn voice_section(&self, language: Language) -> Option<String> {
        self.voice_questions.then(|| {
            say!(
                language,
                "**Voice**\n• In a direct message, send me a voice message instead of typing; I \
                 show what I understood above the answer.",
                "**Voz**\n• Numa mensagem direta, me mande um áudio em vez de digitar; eu mostro \
                 o que entendi acima da resposta.",
            )
        })
    }

    fn lookups_section(&self, language: Language) -> Option<String> {
        let servers = self.servers();
        let on_the_web = WEB_SERVERS.iter().filter(|(s, _)| servers.contains(s));
        let web: Vec<_> = on_the_web.map(|(_, name)| *name).collect();
        let mut bullets = Vec::new();
        if !web.is_empty() {
            let web = web.join(", ");
            bullets.push(say!(language, "• the web ({web})", "• a web ({web})"));
        }
        let described_elsewhere = |server: &str| {
            MARKET_SERVERS.iter().any(|(s, _)| *s == server)
                || WEB_SERVERS.iter().any(|(s, _)| *s == server)
                || CRYPTO_SERVERS.contains(&server)
        };
        let lookups = servers.iter().filter(|s| !described_elsewhere(s));
        bullets.extend(lookups.map(|server| {
            let known = LOOKUPS.iter().find(|(s, _)| s == server);
            let purpose = known.map_or(*server, |(_, what)| what.read_in(language));
            format!("• {purpose}")
        }));
        if bullets.is_empty() {
            return None;
        }
        let bullets = bullets.join("\n");
        Some(say!(
            language,
            "**Looking things up**\n{bullets}\nWhen the conversations don't have the answer I can \
             look it up; anything from outside this server is labelled as such.",
            "**Buscas externas**\n{bullets}\nQuando as conversas não têm a resposta eu posso \
             buscar; o que vem de fora deste servidor é marcado como tal.",
        ))
    }

    /// Only where runs are exported: saying questions are recorded on a deployment that records
    /// nothing is the same mistake as a missing tool.
    fn privacy_section(&self, language: Language) -> Option<String> {
        let statement = recording_statement(language, self.trace_retention_days?);
        Some(say!(
            language,
            "**Privacy**\n• {statement}",
            "**Privacidade**\n• {statement}",
        ))
    }

    /// Alerts and schedules are listed in their own sections, beside how they are asked for, rather
    /// than twice.
    fn commands_section(&self, language: Language) -> Option<String> {
        let mut general = self.commands.clone();
        general.retain(|c| !ALERTS.contains(c) && !SCHEDULED.contains(c));
        let commands = self.command_bullets(&general, language)?;
        Some(say!(
            language,
            "**Commands**\n{commands}",
            "**Comandos**\n{commands}"
        ))
    }
}

fn intro(language: Language) -> String {
    say!(
        language,
        "I'm CyberFriend. I answer questions about what has been said in the channels you're \
         allowed to read, and I cite the messages I used. Mention me, use `/ask`, or send me a \
         direct message.",
        "Eu sou o CyberFriend. Respondo perguntas sobre o que foi dito nos canais que você pode \
         ler, e cito as mensagens que usei. Me mencione, use `/ask` ou me mande uma mensagem \
         direta.",
    )
}

fn conversations(language: Language) -> String {
    say!(
        language,
        "**Conversations**\n\
         • Ask about a channel: `what's the status of the release?`\n\
         • Catch up: `what did I miss in #infra?`\n\
         • What someone said: `what did Ana say about pricing yesterday?`\n\
         • Decisions: `what did we decide about the deploy?`",
        "**Conversas**\n\
         • Sobre um canal: `qual o status do release?`\n\
         • Pôr o papo em dia: `o que eu perdi no #general?`\n\
         • O que alguém disse: `o que o João disse sobre o preço ontem?`\n\
         • Decisões: `o que decidimos sobre o deploy?`",
    )
}

fn audience(language: Language, direct_message: bool) -> String {
    let rule = say!(
        language,
        "In a channel, I only cite what everyone there can read.",
        "Num canal, eu só cito o que todos ali podem ler.",
    );
    // Telling somebody already in a direct message to ask in one is noise.
    if direct_message {
        return rule;
    }
    rule + &say!(
        language,
        " Ask me in a direct message for your full view.",
        " Me pergunte numa mensagem direta para buscar em tudo o que você pode ler.",
    )
}

// --- answering ------------------------------------------------------------

/// Answers questions about the assistant itself; delegates the rest.
pub struct SelfDescriptionAnswerService {
    fallback: Arc<dyn RunAnswerService>,
    pub capabilities: Capabilities,
}

impl SelfDescriptionAnswerService {
    pub fn new(fallback: Arc<dyn RunAnswerService>, capabilities: Capabilities) -> Self {
        Self {
            fallback,
            capabilities,
        }
    }

    fn description(&self, question: &Question) -> Answer {
        // Rendered per question rather than once at startup, because the language is the
        // question's.
        let language = detect(&question.text);
        let direct = question.audience.is_direct();
        Answer {
            // No citations, deliberately: inventing a source for a description of configuration
            // would make it look retrieved. And an empty set of channels, not `None`, which memory
            // refuses to store.
            consulted_channels: Some(Channels::new()),
            ..Answer::new(self.capabilities.describe(language, direct))
        }
    }
}

#[async_trait]
impl RunAnswerService for SelfDescriptionAnswerService {
    async fn answer_run(&self, question: &Question) -> anyhow::Result<RunOutcome> {
        if !self_description_question(&question.text) {
            return self.fallback.answer_run(question).await;
        }
        // From configuration: nothing is searched, as for any other refusal to consult the corpus.
        Ok(answered_with(
            self.description(question),
            features::CAPABILITIES,
            TerminalCause::ConfigurationBlocked,
            Spend::default(),
            Vec::new(),
            Vec::new(),
        ))
    }
}

// --- a slash command typed as a message -----------------------------------

/// A slash command sent as a plain message, or `None`.
///
/// "/forget" arrives as text when the command menu was not used, and the corpus has no idea what it
/// does. Only real command names count, longest first so "/schedule list" is not read as
/// "/schedule".
pub fn typed_command(text: &str) -> Option<Command> {
    let message = pytext::collapse(&text.to_lowercase());
    let typed = message.strip_prefix('/')?;
    let mut commands = [&ALWAYS_AVAILABLE[..], &[NOTIFICATIONS], &SCHEDULED, &ALERTS].concat();
    commands.sort_by_key(|c| Reverse(c.name.len()));
    let is_typed = |c: &Command| {
        let rest = typed.strip_prefix(c.name);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    commands.into_iter().find(is_typed)
}

/// How to run it. Both languages when the message itself has none.
pub fn typed_command_reply(command: &Command, language: Language) -> String {
    let name = command.name;
    let how = |language: Language| {
        say!(
            language,
            "`/{name}` is a slash command, and typed as a message it doesn't run. Type `/` and \
             pick **/{name}** from the menu Discord shows.",
            "`/{name}` é um comando de barra, e digitado como mensagem ele não roda. Digite `/` e \
             escolha **/{name}** no menu que o Discord mostra.",
        )
    };
    match language {
        Language::Unknown => [how(Language::Portuguese), how(Language::English)].join("\n"),
        known => how(known),
    }
}
