//! Turning "alert me if my health factor drops below 1.3" into alerts, with a confirm.
//!
//! [`AlertRequests::propose`] is what a recognised request gets: the address settled, the chain read
//! once, and a reply listing exactly what would be watched, with the reading right now. Nothing is
//! stored. The surface shows that reply with Confirm and Cancel, and only
//! [`AlertRequests::confirm`] creates anything. So a misread request costs a message, never a
//! standing watch.
//!
//! The address rule is the egress guard's, applied once because the sweep has no asker to apply it
//! to: the address the asker typed in this request or one of their last few questions, or else the
//! wallet they saved. Nothing retrieved, and nothing somebody else said, is ever a candidate. The
//! source is stored with the alert, so forgetting the saved wallet removes exactly the alerts that
//! relied on it.
//!
//! A price alert has no wallet and reads no chain: its proposal is the price now, from the same
//! source the sweep will read, and the direction when the request gave only a level ("when BTC hits
//! 100k") is the side the price is not on yet.
//!
//! Every reply is fixed text in the asker's language, and the wallet address appears only where the
//! asker alone reads it, a direct message, as a saved wallet does.
use std::sync::{Arc, LazyLock};

use rust_decimal::Decimal;

use crate::{
    app::{
        alert_intent::AlertIntent,
        alerts::{
            AlertService, dollars, edge_name, fee_tier, level, limit_of, number, percent,
            quoted_at, sweep_minutes,
        },
        clock::{Clock, system_clock},
        language::{Language, detect},
        wording::say,
    },
    domain::{chain::suffix_list, identity::PersonRef},
    ports::alerts::{
        AddressSource, AlertKind, AlertLanguage, AlertRefusal, AlertState, AlertTargets,
        DEFAULT_ALERTS_PER_PERSON, HealthCandidate, LpCandidate, LpTarget, MAX_EDGE_PERCENT,
        MAX_THRESHOLD, MIN_EDGE_PERCENT, MIN_THRESHOLD, NewAlert, PositionAlert, PriceDirection,
        PriceFeed, PriceObservation, PriceTarget, TargetsRead, chain_name, edge_distance,
    },
    pyregex::Pattern,
    pytext,
};

static PORTUGUESE_REQUEST: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"(?i)\b(?:avis\w*|aviz\w*|quando|abaixo|acima|cair|sair|passar|faixa|borda|",
        r"posi[cç]\w*|minha|meu|carteira|alerta|notifique|notifica)\b",
    ))
});

/// The language the reply and the alert's messages are written in.
///
/// The message's own language first, as every fixed reply does. A short request often has too few
/// function words for [`detect`] ("me avisa se o health factor cair abaixo de 1,3" has none it
/// counts), so the request's own Portuguese verbs decide next; then the language the person asked to
/// be answered in; then English.
pub fn alert_language(message: &str, preferred: Option<&str>) -> AlertLanguage {
    match detect(message) {
        Language::Portuguese => return AlertLanguage::Portuguese,
        Language::English => return AlertLanguage::English,
        Language::Unknown => {}
    }
    let preferred = pytext::strip(preferred.unwrap_or_default()).to_lowercase();
    let prefers_portuguese = preferred.starts_with("pt") || preferred.starts_with("portug");
    if PORTUGUESE_REQUEST.is_match(message) || prefers_portuguese {
        AlertLanguage::Portuguese
    } else {
        AlertLanguage::English
    }
}

pub fn alerts_unavailable(language: AlertLanguage) -> String {
    say!(
        language,
        "Alerts aren't available on this deployment, so I can't watch that for you.",
        "Alertas não estão disponíveis nesta instalação, então não consigo acompanhar isso para \
         você.",
    )
}

/// "Uniswap v3 WETH/USDC 0.05% #4558452", in the reader's notation.
pub fn position_name(lp: &LpTarget, language: AlertLanguage) -> String {
    format!(
        "{} {}/{} {} #{}",
        lp.protocol.label(),
        lp.token0_symbol,
        lp.token1_symbol,
        fee_tier(lp.fee, language),
        lp.token_id
    )
}

/// What an alert watches, in one line, for a confirmation or a listing.
pub fn alert_label(alert: &PositionAlert, language: AlertLanguage) -> String {
    match (alert.kind, &alert.price, &alert.lp) {
        (AlertKind::Price, Some(price), _) => return price_label(price, language),
        (AlertKind::LpRange, _, Some(lp)) => return lp_label(alert, lp, language),
        _ => {}
    }
    let chain = alert.chain_name();
    let limit = number(alert.threshold.unwrap_or_default(), language);
    say!(
        language,
        "Aave health factor on {chain} below {limit}",
        "health factor no Aave na {chain} abaixo de {limit}",
    )
}

fn lp_label(alert: &PositionAlert, lp: &LpTarget, language: AlertLanguage) -> String {
    let chain = alert.chain_name();
    let position = position_name(lp, language);
    let Some(edge) = alert.edge_percent else {
        return say!(language, "{position} on {chain}", "{position} na {chain}");
    };
    let within = percent(edge, language);
    say!(
        language,
        "{position} on {chain}, warning within {within} of an edge",
        "{position} na {chain}, aviso a {within} de uma borda",
    )
}

/// "BTC above $100,000", "ETH abaixo de US$ 2.500".
pub fn price_label(price: &PriceTarget, language: AlertLanguage) -> String {
    format!(
        "{} {} {}",
        price.asset,
        direction_name(price.direction, language),
        level(price.level, language)
    )
}

fn direction_name(direction: PriceDirection, language: AlertLanguage) -> String {
    match direction {
        PriceDirection::Above => say!(language, "above", "acima de"),
        PriceDirection::Below => say!(language, "below", "abaixo de"),
    }
}

// --- what a proposal holds ------------------------------------------------------

/// Alerts to create if, and only if, `person` presses Confirm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertProposal {
    pub person: PersonRef,
    pub language: AlertLanguage,
    pub alerts: Vec<NewAlert>,
    /// The confirmation as they read it.
    pub text: String,
}

/// What a recognised request is answered with. A proposal only when there is something to confirm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertReply {
    pub text: String,
    pub proposal: Option<AlertProposal>,
}

impl AlertReply {
    fn only(text: String) -> Self {
        Self {
            text,
            proposal: None,
        }
    }
}

struct Proposed {
    alert: NewAlert,
    line: String,
}

/// Who asks to watch something, and how to answer them.
#[derive(Clone, Copy, Debug)]
pub struct Requester<'a> {
    pub person: &'a PersonRef,
    /// The asker's saved Ethereum addresses the request may use.
    pub saved_wallets: &'a [String],
    pub language: AlertLanguage,
    /// Asked in a direct message, where the asker alone reads the reply.
    pub direct: bool,
}

/// One request, settled: whose, where to read, and how to say it.
struct Request<'a> {
    from: Requester<'a>,
    intent: &'a AlertIntent,
    address: String,
    source: AddressSource,
}

/// Proposing alerts from a request, and creating them on confirmation.
pub struct AlertRequests {
    service: AlertService,
    targets: Arc<dyn AlertTargets>,
    prices: Option<Arc<dyn PriceFeed>>,
    cap: usize,
    minutes: i64,
    clock: Clock,
}

impl AlertRequests {
    pub fn new(service: AlertService, targets: Arc<dyn AlertTargets>, sweep_seconds: f64) -> Self {
        Self {
            service,
            targets,
            prices: None,
            cap: usize::try_from(DEFAULT_ALERTS_PER_PERSON).unwrap_or_default(),
            minutes: sweep_minutes(sweep_seconds),
            clock: system_clock(),
        }
    }

    /// Without a price source, price alerts are answered as unavailable.
    pub fn with_prices(mut self, prices: Arc<dyn PriceFeed>) -> Self {
        self.prices = Some(prices);
        self
    }

    pub fn with_cap(mut self, cap: usize) -> Self {
        self.cap = cap;
        self
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    // --- proposing -----------------------------------------------------------

    /// What would be watched, or why nothing can be. Stores nothing.
    ///
    /// With several saved wallets and none typed, the asker is asked which: an alert on the wrong
    /// wallet is a standing watch nobody wanted.
    pub async fn propose(
        &self,
        intent: &AlertIntent,
        from: Requester<'_>,
    ) -> anyhow::Result<AlertReply> {
        if intent.kind == AlertKind::Price {
            return self.propose_price(from.person, intent, from.language).await;
        }
        let (address, source) = match settled_address(intent, from) {
            Ok(settled) => settled,
            Err(refusal) => return Ok(AlertReply::only(refusal)),
        };
        if let Some(refusal) = limit_refusal(intent, from.language) {
            return Ok(AlertReply::only(refusal));
        }
        let active = self.active(from.person).await?;
        // An edge distance on a position already watched needs no new slot.
        if active.len() >= self.cap && intent.edge_percent.is_none() {
            return Ok(AlertReply::only(self.at_cap(from.language)));
        }
        let read = self
            .targets
            .read(&address, intent.kind, intent.chain)
            .await?;
        tracing::info!(
            kind = intent.kind.as_str(),
            source = source.as_str(),
            found = read.lp.len() + read.health.len(),
            unreachable = read.unreachable.len(),
            "alerts.proposal_read"
        );
        let request = Request {
            from,
            intent,
            address,
            source,
        };
        Ok(self.reply(&request, &read, &active))
    }

    async fn active(&self, person: &PersonRef) -> anyhow::Result<Vec<PositionAlert>> {
        let mut alerts = self.service.list_for(person).await?;
        alerts.retain(PositionAlert::active);
        Ok(alerts)
    }

    fn at_cap(&self, language: AlertLanguage) -> String {
        let cap = self.cap;
        say!(
            language,
            "You already have {cap} alerts, the most I keep for one person. `/alert delete` stops \
             one.",
            "Você já tem {cap} alertas, o máximo que eu mantenho por pessoa. `/alert delete` \
             remove um.",
        )
    }

    fn reply(&self, request: &Request, read: &TargetsRead, active: &[PositionAlert]) -> AlertReply {
        let language = request.from.language;
        let mut kept = proposed(request, read);
        if kept.is_empty() {
            return AlertReply::only(nothing_found(request, read));
        }
        let found = kept.len();
        kept.retain(|p| !covered(&p.alert, active));
        if kept.is_empty() {
            return AlertReply::only(already_watching(language));
        }
        let duplicates = found - kept.len();
        // Adding an edge distance to a watched position takes no slot.
        let room = self.cap.saturating_sub(active.len());
        let mut new = 0;
        kept.retain(|p| {
            let watched = active.iter().any(|a| same_watch(&p.alert, a));
            new += usize::from(!watched);
            watched || new <= room
        });
        if kept.is_empty() {
            return AlertReply::only(self.at_cap(language));
        }
        let mut notes = notes(request, read, duplicates);
        if new > room {
            let (count, cap) = (kept.len(), self.cap);
            notes.push(say!(
                language,
                "Only {count} fit under your limit of {cap} alerts; `/alert delete` frees one.",
                "Só {count} cabem no seu limite de {cap} alertas; `/alert delete` libera espaço.",
            ));
        }
        let text = self.confirmation(request, &kept, notes);
        let proposal = AlertProposal {
            person: request.from.person.clone(),
            language,
            alerts: kept.into_iter().map(|p| p.alert).collect(),
            text: text.clone(),
        };
        AlertReply {
            text,
            proposal: Some(proposal),
        }
    }

    fn confirmation(&self, request: &Request, kept: &[Proposed], notes: Vec<String>) -> String {
        let language = request.from.language;
        // The wallet only where the asker alone reads it, as a saved wallet is.
        let wallet = if request.from.direct {
            let address = &request.address;
            say!(language, " for `{address}`", " na carteira `{address}`")
        } else {
            String::new()
        };
        let mut lines = vec![say!(
            language,
            "Here's what I'll watch{wallet}:",
            "Isto é o que vou acompanhar{wallet}:",
        )];
        lines.extend(kept.iter().map(|p| p.line.clone()));
        if !notes.is_empty() {
            lines.push(String::new());
            lines.extend(notes);
        }
        lines.push(String::new());
        let minutes = self.minutes;
        lines.push(say!(
            language,
            "I check every {minutes} minutes and message you once each time this changes; it is \
             not liquidation protection. Press **Confirm** to start, or **Cancel**.",
            "Eu verifico a cada {minutes} minutos e te mando uma mensagem cada vez que isso \
             mudar; não é proteção contra liquidação. Aperte **Confirmar** para começar, ou \
             **Cancelar**.",
        ));
        lines.join("\n")
    }

    /// A price level: no wallet, no chain, and the price now as the baseline.
    async fn propose_price(
        &self,
        person: &PersonRef,
        intent: &AlertIntent,
        language: AlertLanguage,
    ) -> anyhow::Result<AlertReply> {
        let Some(prices) = self.prices.as_deref() else {
            return Ok(AlertReply::only(say!(
                language,
                "Price alerts aren't available on this deployment, so I can't watch that for you.",
                "Alertas de preço não estão disponíveis nesta instalação, então não consigo \
                 acompanhar isso para você.",
            )));
        };
        let level = intent.level.filter(|level| *level > Decimal::ZERO);
        let (Some(level), Some(asset)) = (level, intent.asset) else {
            return Ok(AlertReply::only(say!(
                language,
                "At what price? For example: `alert me when BTC goes above 100k` or `me avisa se \
                 o ETH cair abaixo de 2500`.",
                "Em qual preço? Por exemplo: `me avisa quando o BTC passar de 100k` ou `me avisa \
                 se o ETH cair abaixo de 2500`.",
            )));
        };
        let active = self.active(person).await?;
        if active.len() >= self.cap {
            return Ok(AlertReply::only(self.at_cap(language)));
        }
        let Some(quote) = price_now(prices, asset).await else {
            return Ok(AlertReply::only(say!(
                language,
                "I couldn't read the {asset} price just now, so I can't show where it is. Try \
                 again in a moment.",
                "Não consegui ler o preço do {asset} agora, então não sei onde ele está. Tente de \
                 novo em instantes.",
            )));
        };
        let proposed = price_proposal(person, level, intent.direction, &quote, language);
        if covered(&proposed.alert, &active) {
            return Ok(AlertReply::only(already_watching(language)));
        }
        let text = self.price_confirmation(&proposed.line, language);
        let proposal = AlertProposal {
            person: person.clone(),
            language,
            alerts: vec![proposed.alert],
            text: text.clone(),
        };
        Ok(AlertReply {
            text,
            proposal: Some(proposal),
        })
    }

    fn price_confirmation(&self, line: &str, language: AlertLanguage) -> String {
        let minutes = self.minutes;
        say!(
            language,
            "Here's what I'll watch:\n{line}\n\nI check every {minutes} minutes and message you \
             once when the price crosses the level, and again only after it has crossed back. \
             Press **Confirm** to start, or **Cancel**.",
            "Isto é o que vou acompanhar:\n{line}\n\nEu verifico a cada {minutes} minutos e te \
             mando uma mensagem quando o preço cruzar o nível, e de novo só depois que ele \
             voltar. Aperte **Confirmar** para começar, ou **Cancelar**.",
        )
    }

    // --- confirming ----------------------------------------------------------

    /// Creates what the proposal listed, and says what was created.
    ///
    /// Duplicates and the cap are enforced again by the store: another request may have been
    /// confirmed between this one's proposal and its press.
    pub async fn confirm(&self, proposal: &AlertProposal) -> anyhow::Result<String> {
        let language = proposal.language;
        let mut created = Vec::new();
        let mut refusals = Vec::new();
        let mut lost = 0;
        for alert in &proposal.alerts {
            match self.service.create(alert.clone(), (self.clock)()).await {
                Ok(Ok(stored)) => created.push(stored),
                Ok(Err(refusal)) => refusals.push(refusal),
                // Reported as "nothing was saved", which is false once something has been.
                Err(error) if created.is_empty() => return Err(error),
                Err(error) => {
                    tracing::warn!(?error, "alerts.not_created");
                    lost += 1;
                }
            }
        }
        tracing::info!(
            created = created.len(),
            refused = refusals.len(),
            "alerts.confirmed"
        );
        if created.is_empty() && refusals.contains(&AlertRefusal::UnknownPerson) {
            return Ok(say!(
                language,
                "I couldn't set that up: I have no record of you yet. Save your wallet with `my \
                 wallet is 0x…` and ask again.",
                "Não consegui criar isso: ainda não tenho registro de você. Salve sua carteira \
                 com `minha carteira é 0x…` e peça de novo.",
            ));
        }
        let mut text = created_text(&created, &refusals, language, self.cap);
        if lost > 0 {
            text.push_str(&say!(
                language,
                "\n\n{lost} could not be saved. Ask again to add what is missing.",
                "\n\n{lost} não puderam ser salvos. Peça de novo para incluir o que falta.",
            ));
        }
        Ok(text)
    }

    // --- listing and deleting ------------------------------------------------

    pub async fn list_for(&self, person: &PersonRef) -> anyhow::Result<Vec<PositionAlert>> {
        self.service.list_for(person).await
    }

    pub async fn delete(&self, person: &PersonRef, alert_id: i64) -> anyhow::Result<bool> {
        self.service.delete(person, alert_id).await
    }
}

/// The address to read and where it came from, or the question to ask instead.
fn settled_address(
    intent: &AlertIntent,
    from: Requester,
) -> Result<(String, AddressSource), String> {
    let language = from.language;
    if let Some(typed) = &intent.address {
        return Ok((typed.clone(), AddressSource::Typed));
    }
    if let [saved] = from.saved_wallets {
        return Ok((saved.clone(), AddressSource::Saved));
    }
    if !from.saved_wallets.is_empty() {
        // Elsewhere others read the reply, and how somebody's wallets end is theirs to tell.
        let wallets = if from.direct {
            format!(" ({})", suffix_list(from.saved_wallets))
        } else {
            String::new()
        };
        return Err(say!(
            language,
            "You have several wallets saved{wallets}. Which one? Ask again with its last four \
             characters, or with the address.",
            "Você tem várias carteiras salvas{wallets}. Qual delas? Peça de novo com os quatro \
             últimos caracteres dela, ou com o endereço.",
        ));
    }
    // Typed by the asker earlier here, with nothing saved: theirs as well.
    let earlier = intent.earlier_address.clone();
    let settled = earlier.map(|address| (address, AddressSource::Typed));
    settled.ok_or_else(|| {
        say!(
            language,
            "Which wallet? Save yours with `my wallet is 0x…` or put the address in the request, \
             and ask again.",
            "Qual carteira? Salve a sua com `minha carteira é 0x…` ou coloque o endereço no \
             pedido, e peça de novo.",
        )
    })
}

fn already_watching(language: AlertLanguage) -> String {
    say!(
        language,
        "I'm already watching all of that. `/alert list` shows your alerts.",
        "Eu já acompanho tudo isso. `/alert list` mostra seus alertas.",
    )
}

/// An unreadable price is said, not raised.
async fn price_now(prices: &dyn PriceFeed, asset: &str) -> Option<PriceObservation> {
    match prices.latest().await {
        Ok(mut found) => found.remove(asset),
        Err(error) => {
            let text = error.to_string();
            tracing::warn!(error = pytext::head(&text, 200), "alerts.price_unreadable");
            None
        }
    }
}

fn limit_refusal(intent: &AlertIntent, language: AlertLanguage) -> Option<String> {
    if intent.kind == AlertKind::LpRange {
        return edge_refusal(intent.edge_percent?, language);
    }
    let low = number(MIN_THRESHOLD, language);
    let high = number(MAX_THRESHOLD, language);
    let Some(threshold) = intent.threshold else {
        return Some(say!(
            language,
            "Below what health factor? For example: `alert me if my health factor drops below \
             1.3`. The limit can be between {low} and {high}.",
            "Abaixo de qual health factor? Por exemplo: `me avisa se o health factor cair abaixo \
             de 1,3`. O limite pode ser entre {low} e {high}.",
        ));
    };
    if (MIN_THRESHOLD..=MAX_THRESHOLD).contains(&threshold) {
        return None;
    }
    let value = number(threshold, language);
    Some(say!(
        language,
        "I can watch a health factor limit between {low} and {high}, and {value} is outside that. \
         Below {low} the message would arrive about when the liquidation does.",
        "Consigo acompanhar um limite de health factor entre {low} e {high}, e {value} está fora \
         disso. Abaixo de {low} a mensagem chegaria mais ou menos junto com a liquidação.",
    ))
}

fn edge_refusal(edge: Decimal, language: AlertLanguage) -> Option<String> {
    if (MIN_EDGE_PERCENT..=MAX_EDGE_PERCENT).contains(&edge) {
        return None;
    }
    let low = percent(MIN_EDGE_PERCENT, language);
    let high = percent(MAX_EDGE_PERCENT, language);
    let value = percent(edge, language);
    Some(say!(
        language,
        "I can warn you between {low} and {high} from a range edge, and {value} is outside that.",
        "Consigo avisar entre {low} e {high} de uma borda da faixa, e {value} está fora disso.",
    ))
}

/// Whether two alerts are the same watch, as the store's unique index says.
fn same_watch(new: &NewAlert, stored: &PositionAlert) -> bool {
    let token = |lp: &Option<LpTarget>| lp.as_ref().map(|lp| lp.token_id.clone());
    let address = |address: &Option<String>| address.as_deref().unwrap_or_default().to_lowercase();
    new.kind == stored.kind
        && new.chain == stored.chain
        && address(&new.address) == address(&stored.address)
        && token(&new.lp) == token(&stored.lp)
        && new.threshold.unwrap_or_default() == stored.threshold.unwrap_or_default()
        && new.price == stored.price
}

/// An active alert already does what this one would.
///
/// The edge distance counts only when this one has one: asking for a warning near the edge of a
/// position already watched is offered, and the store then adds the distance to the existing alert;
/// a plain range request for a position with an edge warning is already covered by it.
fn covered(alert: &NewAlert, active: &[PositionAlert]) -> bool {
    let wants_edge = alert.edge_percent.is_some();
    let does = |a: &&PositionAlert| !wants_edge || a.edge_percent == alert.edge_percent;
    active
        .iter()
        .filter(does)
        .any(|stored| same_watch(alert, stored))
}

fn proposed(request: &Request, read: &TargetsRead) -> Vec<Proposed> {
    if request.intent.kind == AlertKind::AaveHealth {
        let health = |c: &HealthCandidate| Some(health_proposal(request, c, c.health_factor?));
        return read.health.iter().filter_map(health).collect();
    }
    let wanted = |c: &&LpCandidate| {
        let named = request.intent.token_id.as_ref();
        named.is_none_or(|token_id| *token_id == c.target.token_id)
    };
    let positions = read.lp.iter().filter(wanted);
    positions.map(|c| lp_proposal(request, c)).collect()
}

/// An alert on the requested address; the caller sets what it watches there.
fn new_alert(request: &Request, chain: &str) -> NewAlert {
    let from = &request.from;
    NewAlert {
        chain: Some(chain.into()),
        address: Some(request.address.clone()),
        address_source: Some(request.source),
        ..NewAlert::new(from.person.clone(), request.intent.kind, from.language)
    }
}

/// The side of the level the price is on, as `alerts::price_state` counts it.
fn side(direction: PriceDirection, level: Decimal, price: Decimal) -> AlertState {
    let above = match direction {
        PriceDirection::Above => price >= level,
        PriceDirection::Below => price > level,
    };
    if above {
        AlertState::Above
    } else {
        AlertState::Below
    }
}

fn price_proposal(
    person: &PersonRef,
    level_usd: Decimal,
    direction: Option<PriceDirection>,
    quote: &PriceObservation,
    language: AlertLanguage,
) -> Proposed {
    // "When BTC hits 100k" names no side: it is the one the price is not on.
    let chosen = direction.unwrap_or(if level_usd > quote.price {
        PriceDirection::Above
    } else {
        PriceDirection::Below
    });
    let state = side(chosen, level_usd, quote.price);
    let (asset, source) = (&quote.asset, &quote.source);
    let direction = direction_name(chosen, language);
    let level = level(level_usd, language);
    let price = dollars(quote.price, language);
    let time = quoted_at(quote.as_of);
    let mut line = say!(
        language,
        "• **{asset}** {direction} **{level}** · now **{price}** ({source}, {time})",
        "• **{asset}** {direction} **{level}** · agora **{price}** ({source}, {time})",
    );
    if state == chosen.state() {
        line += &say!(
            language,
            ", already there: I'll message you the next time it crosses, after it has come back",
            ", já está lá: te aviso na próxima vez que cruzar, depois de voltar",
        );
    }
    let alert = NewAlert {
        price: Some(PriceTarget {
            asset: asset.clone(),
            direction: chosen,
            level: level_usd,
        }),
        state,
        last_value: Some(quote.price),
        ..NewAlert::new(person.clone(), AlertKind::Price, language)
    };
    Proposed { alert, line }
}

fn health_proposal(request: &Request, found: &HealthCandidate, health: Decimal) -> Proposed {
    let language = request.from.language;
    let threshold = limit_of(request.intent.threshold);
    let chain = chain_name(&found.chain);
    let limit = number(threshold, language);
    let now = number(health, language);
    let mut line = say!(
        language,
        "• **{chain}** — Aave health factor below **{limit}** · now **{now}**",
        "• **{chain}** — health factor no Aave abaixo de **{limit}** · agora **{now}**",
    );
    let state = if health < threshold {
        line += &say!(
            language,
            ", already below: I'll message you when it recovers",
            ", já abaixo: te aviso quando ele se recuperar",
        );
        AlertState::Below
    } else {
        AlertState::Ok
    };
    let alert = NewAlert {
        threshold: Some(threshold),
        state,
        last_value: Some(health),
        ..new_alert(request, &found.chain)
    };
    Proposed { alert, line }
}

fn lp_proposal(request: &Request, found: &LpCandidate) -> Proposed {
    let language = request.from.language;
    let out = found.state == AlertState::OutOfRange;
    let mut line = lp_line(found, out, language);
    let edge = request.intent.edge_percent;
    let state = match edge {
        Some(edge) if !out => {
            let (state, note) = edge_note(found, edge, language);
            line += &note;
            state
        }
        _ => found.state,
    };
    let alert = NewAlert {
        lp: Some(found.target.clone()),
        state,
        last_value: Some(found.tick.into()),
        edge_percent: edge,
        ..new_alert(request, &found.chain)
    };
    Proposed { alert, line }
}

fn lp_line(found: &LpCandidate, out: bool, language: AlertLanguage) -> String {
    let chain = chain_name(&found.chain);
    let position = position_name(&found.target, language);
    let (low, high) = (
        number(found.price_lower, language),
        number(found.price_upper, language),
    );
    let (quote, base) = (&found.quote_symbol, &found.base_symbol);
    let price = number(found.price, language);
    let state = if out {
        say!(language, "out of range", "fora da faixa")
    } else {
        say!(language, "in range", "dentro da faixa")
    };
    let line = say!(
        language,
        "• **{chain}** — {position}, range {low} – {high} {quote} per {base} · now {state} at \
         {price}",
        "• **{chain}** — {position}, faixa {low} – {high} {quote} por {base} · agora {state} em \
         {price}",
    );
    if !out {
        return line;
    }
    line + &say!(
        language,
        ": I'll message you when it's back in range",
        ": te aviso quando voltar para a faixa",
    )
}

/// The baseline against the edge distance, and how far the nearer edge is now.
fn edge_note(
    found: &LpCandidate,
    edge_percent: Decimal,
    language: AlertLanguage,
) -> (AlertState, String) {
    let near = edge_distance(found.price, found.price_lower, found.price_upper);
    let distance = percent(near.percent, language);
    let edge = edge_name(near.edge, language);
    let within = percent(edge_percent, language);
    let note = say!(
        language,
        " · **{distance} from the {edge} edge**; I'll warn you within {within}",
        " · **a {distance} da borda {edge}**; te aviso a {within}",
    );
    if near.percent > edge_percent {
        return (AlertState::InRange, note);
    }
    let already = say!(
        language,
        " (already that near: I'll warn you after it moves away and back)",
        " (já está perto assim: te aviso depois que se afastar e voltar)",
    );
    (AlertState::NearEdge, note + &already)
}

fn chain_names(keys: &[String]) -> String {
    let names: Vec<_> = keys.iter().map(|key| chain_name(key)).collect();
    names.join(", ")
}

fn nothing_found(request: &Request, read: &TargetsRead) -> String {
    let (language, intent) = (request.from.language, request.intent);
    if read.lp.is_empty() && read.health.is_empty() && !read.unreachable.is_empty() {
        return say!(
            language,
            "I couldn't read the chain just now, so I can't tell what to watch. Try again in a \
             moment.",
            "Não consegui ler a blockchain agora, então não sei o que acompanhar. Tente de novo \
             em instantes.",
        );
    }
    let place = intent.chain.map(|key| {
        let chain = chain_name(key);
        say!(language, " on {chain}", " na {chain}")
    });
    let place = place.unwrap_or_default();
    if intent.kind == AlertKind::AaveHealth {
        return say!(
            language,
            "There's no Aave debt{place}, so there's no health factor to watch.",
            "Não há dívida no Aave{place}, então não há health factor para acompanhar.",
        );
    }
    match intent.token_id.as_ref().filter(|_| !read.lp.is_empty()) {
        Some(token_id) => say!(
            language,
            "I don't see an open position #{token_id}{place}.",
            "Não encontrei uma posição aberta #{token_id}{place}.",
        ),
        None => say!(
            language,
            "I found no open Uniswap positions{place}, so there's nothing to watch.",
            "Não encontrei posições abertas na Uniswap{place}, então não há o que acompanhar.",
        ),
    }
}

/// What the list above leaves out, said rather than implied.
fn notes(request: &Request, read: &TargetsRead, duplicates: usize) -> Vec<String> {
    let language = request.from.language;
    let mut notes = Vec::new();
    if request.intent.kind == AlertKind::LpRange {
        notes.push(say!(
            language,
            "Positions you open later aren't covered; ask again after opening one.",
            "Posições que você abrir depois não entram; peça de novo depois de abrir uma.",
        ));
    }
    if !read.unreachable.is_empty() {
        let chains = chain_names(&read.unreachable);
        notes.push(say!(
            language,
            "I couldn't read {chains} just now, so nothing there is included.",
            "Não consegui ler {chains} agora, então nada de lá está incluído.",
        ));
    }
    if !read.incomplete.is_empty() {
        let chains = chain_names(&read.incomplete);
        notes.push(say!(
            language,
            "Some positions on {chains} couldn't be listed, so they may be missing.",
            "Algumas posições na {chains} não puderam ser listadas, então podem estar faltando.",
        ));
    }
    if duplicates > 0 {
        notes.push(say!(
            language,
            "{duplicates} of these are already being watched, so they're left out.",
            "{duplicates} delas já estão sendo acompanhadas, então ficaram de fora.",
        ));
    }
    notes
}

fn created_text(
    created: &[PositionAlert],
    refusals: &[AlertRefusal],
    language: AlertLanguage,
    cap: usize,
) -> String {
    let mut lines = vec![if created.is_empty() {
        say!(language, "Nothing new was set up.", "Nada novo foi criado.")
    } else {
        say!(
            language,
            "Done. I'm watching:",
            "Pronto. Estou acompanhando:"
        )
    }];
    for alert in created {
        let label = alert_label(alert, language);
        lines.push(format!("• **{}** — {label}", alert.id));
    }
    let refused = refusal_notes(refusals, language, cap);
    if !refused.is_empty() {
        lines.push(String::new());
        lines.extend(refused);
    }
    lines.push(String::new());
    lines.push(say!(
        language,
        "`/alert list` shows them; `/alert delete` stops one.",
        "`/alert list` mostra todos; `/alert delete` remove um.",
    ));
    lines.join("\n")
}

fn refusal_notes(refusals: &[AlertRefusal], language: AlertLanguage, cap: usize) -> Vec<String> {
    let of = |refusal| refusals.iter().filter(|r| **r == refusal).count();
    let duplicates = of(AlertRefusal::Duplicate);
    let over = of(AlertRefusal::AtCap);
    let failed = refusals.len() - duplicates - over;
    let mut notes = Vec::new();
    if duplicates > 0 {
        notes.push(say!(
            language,
            "{duplicates} were already being watched.",
            "{duplicates} já estavam sendo acompanhados.",
        ));
    }
    if over > 0 {
        notes.push(say!(
            language,
            "{over} didn't fit under your limit of {cap} alerts.",
            "{over} não couberam no seu limite de {cap} alertas.",
        ));
    }
    if failed > 0 {
        notes.push(say!(
            language,
            "{failed} couldn't be saved.",
            "{failed} não puderam ser salvos.",
        ));
    }
    notes
}
