//! A wallet's activity as Discord markdown: figures only, in the asker's language.
//!
//! Shown verbatim: the first line is a header the citation already carries and is dropped, so the
//! period is stated again in the body. No model writes a figure here.
//!
//! Counterparties are the privacy question. In a DM every address is printed in full, never shortened:
//! first-four/last-four is exactly the view address poisoning is built to fool. In a channel a
//! counterparty is "an external address": who the owner paid is theirs to share, and the amounts alone
//! are what the question is about. The wallet itself is named by its last four characters there, as
//! the portfolio names it.
use std::{collections::BTreeMap, sync::LazyLock};

use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        currency::{Conversion, beside_in_brackets, portuguese_digits, rate_lines},
        language::{Language, detect},
        wallet_activity::ActivityWindow,
    },
    pydecimal::PyDecimal,
    pyregex::Pattern,
    pytext,
};

use super::{
    activity::{Action, ChainActivity, Kind, Leg, Part, Recognised, leg_usd, net_by_asset},
    activity_explorer::MAX_ROWS,
    positions_render::amount,
};

/// Actions listed per chain; the rest are counted, never dropped silently.
pub const MAX_LINES: usize = 10;

static PORTUGUESE_ASK: LazyLock<Pattern> = LazyLock::new(|| {
    let words =
        r"carteira|transa[cç][oõ]es|movimenta\w*|fez|ontem|semana|[uú]ltimos|dias|hist[oó]rico";
    Pattern::new(&format!(r"(?i)\b(?:{words})\b"))
});

/// Portuguese or English, never unknown: every line is fixed text.
pub fn activity_language(question: &str) -> Language {
    match detect(question) {
        Language::Unknown if PORTUGUESE_ASK.is_match(question) => Language::Portuguese,
        Language::Unknown => Language::English,
        known => known,
    }
}

// --- the phrases --------------------------------------------------------------

/// What one language says. `{name}` is a value put in by [`fill`].
struct Phrases {
    header: &'static str,
    period: &'static str,
    default: &'static str,
    clamped: &'static str,
    chain: &'static str,
    one: &'static str,
    many: &'static str,
    empty: &'static str,
    unread: &'static str,
    stale: &'static str,
    more: &'static str,
    external: &'static str,
    swap: &'static str,
    open: &'static str,
    add: &'static str,
    remove: &'static str,
    collect: &'static str,
    withdrawal: &'static str,
    change: &'static str,
    lending: &'static str,
    sent: &'static str,
    received: &'static str,
    other: &'static str,
    gas: &'static str,
    gas_none: &'static str,
    tx_one: &'static str,
    tx_many: &'static str,
    relayed: &'static str,
    hidden: &'static str,
    unsolicited: &'static str,
    zero_value: &'static str,
    dust: &'static str,
    lookalike: &'static str,
    truncated: &'static str,
    unlisted: &'static str,
    no_wrappers: &'static str,
    footer: &'static str,
    time: &'static str,
    span: &'static str,
}

const EN: Phrases = Phrases {
    header: "Activity of {who} — {span}",
    period: "_Period: {span}{note}._",
    default: " (no period named, so the last 7 days)",
    clamped: " (at most 30 days are read at a time)",
    chain: "**{chain}** — {count}",
    one: "1 action",
    many: "{count} actions",
    empty: "{chains} — no activity",
    unread: "**{chain}** — could not be read ({reason}); this is not the same as no activity",
    stale: "⚠️ **{chain}**: the explorer has only indexed up to {until} UTC, so anything after that \
         is missing here, not absent",
    more: "…and {count} more.",
    external: "an external address",
    swap: "swapped {out} → {into}{usd}",
    open: "Uniswap: opened a position{token} — {flows}{usd}",
    add: "Uniswap: added liquidity — {flows}{usd}",
    remove: "Uniswap: removed liquidity — {flows}{usd}",
    collect: "Uniswap: collected fees — {flows}{usd}",
    withdrawal: "Uniswap: LP withdrawal (liquidity and/or fees) — {flows}{usd}",
    change: "Uniswap: liquidity change — {flows}{usd}",
    lending: "Aave: {parts}",
    sent: "sent {amounts}{usd} to {who}",
    received: "received {amounts}{usd} from {who}",
    other: "called {method} on {who}",
    gas: "Gas paid by this wallet: {eth} ETH{usd} on {count}",
    gas_none: "Gas paid by this wallet: none",
    tx_one: "1 transaction",
    tx_many: "{count} transactions",
    relayed: "; {count} more submitted by a relayer (any cut it took is listed as a transfer)",
    hidden: "Hidden: {items}",
    unsolicited: "{count} unsolicited token transfer(s)",
    zero_value: "{count} zero-value transfer(s)",
    dust: "{count} dust deposit(s) under $0.01",
    lookalike: "⚠️ {count} of the hidden transfers used an address imitating one this wallet really \
         transacted with (same first and last characters): address poisoning. Copy an address in \
         full from a trusted place, never from the wallet's history.",
    truncated: "More activity than shown: only the latest {rows} records were read.",
    unlisted: "unlisted token",
    no_wrappers: "Aave's tokens could not be identified, so Aave actions may be missing.",
    footer: "_USD at current prices (each chain's Aave oracle), not at the time of each action. Tokens \
         others send are shown only when this deployment recognises them (USDC, USDT, DAI, WETH \
         and each chain's Aave assets); other tokens appear only in the wallet's own \
         transactions._",
    time: "%d %b %H:%M",
    span: "%d %b %Y %H:%M",
};

const PT: Phrases = Phrases {
    header: "Atividade de {who} — {span}",
    period: "_Período: {span}{note}._",
    default: " (nenhum período pedido, então os últimos 7 dias)",
    clamped: " (leio no máximo 30 dias por vez)",
    chain: "**{chain}** — {count}",
    one: "1 ação",
    many: "{count} ações",
    empty: "{chains} — nenhuma atividade",
    unread: "**{chain}** — não foi possível ler ({reason}); isso não é o mesmo que sem atividade",
    stale: "⚠️ **{chain}**: o explorador só indexou até {until} UTC, então o que aconteceu depois não \
         aparece aqui — não quer dizer que não houve",
    more: "…e mais {count}.",
    external: "um endereço externo",
    swap: "trocou {out} → {into}{usd}",
    open: "Uniswap: abriu uma posição{token} — {flows}{usd}",
    add: "Uniswap: adicionou liquidez — {flows}{usd}",
    remove: "Uniswap: removeu liquidez — {flows}{usd}",
    collect: "Uniswap: coletou taxas — {flows}{usd}",
    withdrawal: "Uniswap: saque de LP (liquidez e/ou taxas) — {flows}{usd}",
    change: "Uniswap: mudança de liquidez — {flows}{usd}",
    lending: "Aave: {parts}",
    sent: "enviou {amounts}{usd} para {who}",
    received: "recebeu {amounts}{usd} de {who}",
    other: "chamou {method} em {who}",
    gas: "Gas pago por esta carteira: {eth} ETH{usd} em {count}",
    gas_none: "Gas pago por esta carteira: nenhum",
    tx_one: "1 transação",
    tx_many: "{count} transações",
    relayed: "; mais {count} enviadas por um relayer (qualquer valor que ele cobrou aparece como \
         transferência)",
    hidden: "Ocultos: {items}",
    unsolicited: "{count} transferência(s) de token não solicitada(s)",
    zero_value: "{count} transferência(s) de valor zero",
    dust: "{count} depósito(s) de poeira abaixo de US$ 0,01",
    lookalike: "⚠️ {count} das transferências ocultas usaram um endereço que imita um com que esta \
         carteira realmente transacionou (mesmos primeiros e últimos caracteres): envenenamento de \
         endereço. Copie um endereço inteiro de um lugar confiável, nunca do histórico da \
         carteira.",
    truncated: "Há mais atividade do que a mostrada: só os {rows} registros mais recentes foram lidos.",
    unlisted: "token não listado",
    no_wrappers: "Não consegui identificar os tokens do Aave, então ações no Aave podem faltar.",
    footer: "_USD a preços atuais (oráculo do Aave de cada rede), não do momento de cada ação. Tokens \
         enviados por terceiros só aparecem se esta instalação os reconhece (USDC, USDT, DAI, WETH \
         e os ativos do Aave de cada rede); outros tokens só aparecem nas transações da própria \
         carteira._",
    time: "%d/%m %H:%M",
    span: "%d/%m/%Y %H:%M",
};
/// The phrase with each `{name}` replaced by its value.
fn fill(phrase: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::new();
    let mut rest = phrase;
    while let Some((before, after)) = rest.split_once('{') {
        let (name, following) = after.split_once('}').unwrap_or((after, ""));
        let value = values.iter().find(|(known, _)| *known == name);
        filled += before;
        filled += value.map_or("", |(_, value)| value);
        rest = following;
    }
    filled + rest
}

/// One language's phrasing, and whether counterparties may be named.
struct Words<'a> {
    portuguese: bool,
    private: bool,
    /// The asker's preferred currency, added beside every dollar figure.
    conversion: Option<&'a Conversion>,
}

impl Words<'_> {
    fn phrases(&self) -> &'static Phrases {
        if self.portuguese { &PT } else { &EN }
    }

    fn verb<'v>(&self, verb: &'v str) -> &'v str {
        match verb {
            _ if !self.portuguese => verb,
            "supplied" => "depositou",
            "withdrew" => "sacou",
            "borrowed" => "pegou emprestado",
            "repaid" => "pagou",
            "received" => "recebeu",
            "paid" => "enviou",
            other => other,
        }
    }

    fn figure(&self, figure: String) -> String {
        if self.portuguese {
            portuguese_digits(&figure)
        } else {
            figure
        }
    }

    fn number(&self, value: &PyDecimal) -> String {
        self.figure(amount(value))
    }

    fn usd(&self, value: Option<&PyDecimal>) -> String {
        let Some(value) = value else {
            return String::new();
        };
        let sign = if self.portuguese { "US$ " } else { "$" };
        let figure = self.figure(value.grouped(2));
        let second = beside_in_brackets(self.conversion, value);
        format!(" (≈ {sign}{figure}{second})")
    }

    fn reason<'r>(&self, reason: &'r str) -> &'r str {
        match reason {
            "timed out" if self.portuguese => "tempo esgotado",
            "could not be reached" if self.portuguese => "sem resposta",
            other => other,
        }
    }

    fn party(&self, address: &str) -> String {
        if address.is_empty() {
            "?".into()
        } else if self.private {
            format!("`{address}`")
        } else {
            self.phrases().external.into()
        }
    }

    fn span(&self, moment: DateTime<Utc>) -> String {
        moment.format(self.phrases().span).to_string()
    }
}

/// "1 action", "3 actions".
fn count_of(one: &str, many: &str, count: usize) -> String {
    match count {
        1 => one.into(),
        _ => counted(many, count),
    }
}

fn counted(phrase: &str, count: usize) -> String {
    fill(phrase, &[("count", &count.to_string())])
}

// --- the answer ---------------------------------------------------------------

/// The whole answer. `known` is each chain's recognised tokens, by chain key.
pub fn render_activity(
    address: &str,
    window: &ActivityWindow,
    chains: &[ChainActivity],
    known: &BTreeMap<&'static str, Recognised>,
    language: Language,
    private: bool,
    conversion: Option<&Conversion>,
) -> String {
    let words = Words {
        portuguese: language == Language::Portuguese,
        private,
        conversion,
    };
    let phrases = words.phrases();
    let (start, end) = (words.span(window.start), words.span(window.end));
    let span = format!("{start} – {end} UTC");
    // The header is dropped from the body but quoted by the citation footer, which is posted too: in
    // a channel it names the wallet as the body does.
    let who = if private {
        format!("`{address}`")
    } else {
        format!("…{}", pytext::tail(address, 4))
    };
    let note = match window {
        ActivityWindow { clamped: true, .. } => phrases.clamped,
        ActivityWindow { named: true, .. } => "",
        _ => phrases.default,
    };
    let mut lines = vec![
        fill(phrases.header, &[("who", &who), ("span", &span)]),
        fill(phrases.period, &[("span", &span), ("note", note)]),
    ];
    for chain in chains {
        lines.extend(chain_section(chain, known.get(chain.chain.key), &words));
    }
    let quiet =
        |c: &&ChainActivity| c.unreachable.is_none() && c.stale_until.is_none() && !has_news(c);
    let quiet = chains.iter().filter(quiet);
    let quiet: Vec<String> = quiet.map(|c| format!("**{}**", c.chain.name)).collect();
    if !quiet.is_empty() {
        lines.push(String::new());
        lines.push(fill(phrases.empty, &[("chains", &quiet.join(", "))]));
    }
    lines.push(String::new());
    lines.push(phrases.footer.into());
    lines.extend(rate_lines(conversion));
    lines.join("\n")
}

fn has_news(chain: &ChainActivity) -> bool {
    !chain.actions.is_empty()
        || chain.hidden.total() > 0
        || chain.gas_transactions > 0
        || chain.truncated
}

/// What there is to say about one chain, an empty line first; nothing for one where nothing happened.
fn chain_section(chain: &ChainActivity, known: Option<&Recognised>, words: &Words) -> Vec<String> {
    let phrases = words.phrases();
    let name = chain.chain.name;
    let mut lines = Vec::new();
    if let Some(reason) = &chain.unreachable {
        let values = [("chain", name), ("reason", words.reason(reason))];
        return vec![String::new(), fill(phrases.unread, &values)];
    }
    if let Some(until) = chain.stale_until {
        let values = [("chain", name), ("until", &words.span(until))];
        lines.extend([String::new(), fill(phrases.stale, &values)]);
    }
    if let Some(known) = known.filter(|_| has_news(chain)) {
        lines.push(String::new());
        lines.extend(
            Section {
                chain,
                known,
                words,
            }
            .lines(),
        );
    }
    lines
}

/// One chain's actions, being written out.
struct Section<'a> {
    chain: &'a ChainActivity,
    known: &'a Recognised,
    words: &'a Words<'a>,
}

impl Section<'_> {
    fn lines(&self) -> Vec<String> {
        let phrases = self.words.phrases();
        let actions = &self.chain.actions;
        let count = count_of(phrases.one, phrases.many, actions.len());
        let values = [("chain", self.chain.chain.name), ("count", &count)];
        let mut lines = vec![fill(phrases.chain, &values)];
        for action in actions.iter().take(MAX_LINES) {
            let at = action.at.format(phrases.time);
            lines.push(format!("`{at}` {}", self.action(action)));
        }
        if actions.len() > MAX_LINES {
            lines.push(counted(phrases.more, actions.len() - MAX_LINES));
        }
        lines.push(self.gas());
        lines.extend(self.warnings());
        lines
    }

    fn action(&self, action: &Action) -> String {
        let phrases = self.words.phrases();
        match action.kind {
            Kind::Swap => self.swap(action),
            Kind::Liquidity => self.liquidity(action),
            Kind::Lending => {
                let parts: Vec<String> = action.parts.iter().map(|p| self.part(p)).collect();
                fill(phrases.lending, &[("parts", &parts.join("; "))])
            }
            Kind::Sent => self.transfer(phrases.sent, action),
            Kind::Received => self.transfer(phrases.received, action),
            Kind::Other => {
                let method = match &*action.detail {
                    "" => "`?`".into(),
                    method => format!("`{method}`"),
                };
                let who = self.words.party(&action.called);
                fill(phrases.other, &[("method", &method), ("who", &who)])
            }
        }
    }

    fn transfer(&self, phrase: &str, action: &Action) -> String {
        let counterparty = action.legs.first().map_or("", |leg| &leg.counterparty);
        let values = [
            ("amounts", &*self.flows(&action.legs, false)),
            ("usd", &self.words.usd(self.worth(&action.legs).as_ref())),
            ("who", &self.words.party(counterparty)),
        ];
        fill(phrase, &values)
    }

    fn liquidity(&self, action: &Action) -> String {
        let phrases = self.words.phrases();
        let phrase = match &*action.detail {
            "open" => phrases.open,
            "add" => phrases.add,
            "remove" => phrases.remove,
            "collect" => phrases.collect,
            "withdrawal" => phrases.withdrawal,
            _ => phrases.change,
        };
        let token = match &*action.token_id {
            "" => String::new(),
            id => format!(" #{id}"),
        };
        let values = [
            ("token", &*token),
            ("flows", &self.flows(&action.legs, true)),
            ("usd", &self.words.usd(self.worth(&action.legs).as_ref())),
        ];
        fill(phrase, &values)
    }

    fn part(&self, part: &Part) -> String {
        let leg = Leg {
            token: part.asset.clone(),
            symbol: part.symbol.clone(),
            amount: part.amount.clone(),
            counterparty: String::new(),
            wrapper: None,
            to_contract: false,
            known: false,
        };
        let worth = leg_usd(&leg, &self.chain.prices, self.known);
        format!(
            "{} {} {}{}",
            self.words.verb(part.verb),
            self.words.number(&part.amount),
            part.symbol,
            self.words.usd(worth.as_ref()),
        )
    }

    fn swap(&self, action: &Action) -> String {
        let (gave, got): (Vec<Leg>, Vec<Leg>) = net_legs(&action.legs)
            .into_iter()
            .partition(|leg| leg.amount.is_negative());
        let worth = self.worth(&gave).filter(|worth| !worth.is_zero());
        let worth = worth.or_else(|| self.worth(&got));
        let values = [
            ("out", &*self.flows(&gave, false)),
            ("into", &self.flows(&got, false)),
            ("usd", &self.words.usd(worth.as_ref())),
        ];
        fill(self.words.phrases().swap, &values)
    }

    fn flows(&self, legs: &[Leg], signed: bool) -> String {
        let shown = |leg: Leg| {
            let sign = match (signed, leg.amount.is_positive()) {
                (false, _) => "",
                (true, true) => "+",
                (true, false) => "−",
            };
            let symbol = match &*leg.symbol {
                "" => self.words.phrases().unlisted,
                symbol => symbol,
            };
            format!("{sign}{} {symbol}", self.words.number(&leg.amount.abs()))
        };
        let shown: Vec<String> = net_legs(legs).into_iter().map(shown).collect();
        if shown.is_empty() {
            return "—".into();
        }
        shown.join(", ")
    }

    /// What the legs are worth now, or `None` when any of them is unpriced.
    fn worth(&self, legs: &[Leg]) -> Option<PyDecimal> {
        if legs.is_empty() {
            return None;
        }
        let worth = |leg| leg_usd(leg, &self.chain.prices, self.known);
        let values: Option<Vec<PyDecimal>> = legs.iter().map(worth).collect();
        Some(values?.into_iter().sum())
    }

    fn gas(&self) -> String {
        let phrases = self.words.phrases();
        let relayed = match self.chain.relayed {
            0 => String::new(),
            count => counted(phrases.relayed, count),
        };
        if self.chain.gas_transactions == 0 {
            return format!("{}{relayed}", phrases.gas_none);
        }
        let price = self.chain.prices.get(&self.known.weth);
        let usd = price.map(|price| &self.chain.gas * price);
        let count = count_of(phrases.tx_one, phrases.tx_many, self.chain.gas_transactions);
        let values = [
            ("eth", &*self.words.number(&self.chain.gas)),
            ("usd", &self.words.usd(usd.as_ref())),
            ("count", &count),
        ];
        fill(phrases.gas, &values) + &relayed
    }

    fn warnings(&self) -> Vec<String> {
        let phrases = self.words.phrases();
        let hidden = &self.chain.hidden;
        let items = [
            (phrases.unsolicited, hidden.unsolicited),
            (phrases.zero_value, hidden.zero_value),
            (phrases.dust, hidden.dust),
        ];
        let items = items.into_iter().filter(|(_, count)| *count > 0);
        let items: Vec<String> = items
            .map(|(phrase, count)| counted(phrase, count))
            .collect();
        let mut lines = Vec::new();
        if !items.is_empty() {
            lines.push(fill(phrases.hidden, &[("items", &items.join(", "))]));
        }
        if hidden.lookalike > 0 {
            lines.push(counted(phrases.lookalike, hidden.lookalike));
        }
        if self.chain.truncated {
            lines.push(fill(phrases.truncated, &[("rows", &MAX_ROWS.to_string())]));
        }
        if !self.chain.wrappers_known {
            lines.push(phrases.no_wrappers.into());
        }
        lines
    }
}

/// One leg per asset, carrying its net amount.
fn net_legs(legs: &[Leg]) -> Vec<Leg> {
    let net = net_by_asset(legs).into_iter();
    let first = |token: &str| legs.iter().find(|leg| leg.token == token).cloned();
    net.filter_map(|(token, amount)| {
        Some(Leg {
            amount,
            ..first(&token)?
        })
    })
    .collect()
}
