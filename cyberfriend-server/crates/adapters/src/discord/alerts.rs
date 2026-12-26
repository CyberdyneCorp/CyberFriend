//! Position alerts on Discord: the Confirm button, and what `/alert list` shows.
//!
//! A recognised alert request is answered with what would be watched and two buttons, which only the
//! asker can press. Confirm creates the alerts and replaces the prompt with what was created, Cancel
//! replaces it with "nothing was created", and after five minutes of neither the prompt says that it
//! expired. Every outcome takes the buttons away.
//!
//! A slash command's prompt is ephemeral. A direct message's is a reply in the DM. A mention in a
//! channel gets a reply in the channel, whose buttons still answer to the asker alone.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        alert_requests::{AlertProposal, alert_label},
        alerts::{dollars, number},
    },
    ports::alerts::{AlertKind, AlertLanguage, AlertState, PositionAlert},
};

use super::{
    formatting::relative_time,
    interactions::Interaction,
    model::ChatMessage,
    outbound::{Body, Button, ButtonStyle},
    outbox::Outbox,
    rest::Rest,
    ui::View,
    views::{Call, Prompt, RequesterOnly, redraw},
    wording::say,
};

/// How long the buttons stay live. Nothing is waiting on them, and reading what will be watched
/// takes a moment.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(300);

/// Consecutive failed reads before a listing says an alert is failing: an hour at the default sweep.
pub const FAILING_AFTER: i32 = 12;

/// Portuguese for a Portuguese Discord client, English otherwise.
pub fn locale_language(locale: &str) -> AlertLanguage {
    if locale.to_lowercase().starts_with("pt") {
        AlertLanguage::Portuguese
    } else {
        AlertLanguage::English
    }
}

// --- the confirmation ---------------------------------------------------------------

/// Creates the alerts of a proposal and says what was created.
pub type Confirm = Call<AlertProposal, String>;

const CONFIRM: usize = 0;

/// Confirm and Cancel for one proposal, answerable by its asker alone.
pub struct AlertConfirmView {
    base: RequesterOnly,
    proposal: AlertProposal,
    confirm: Confirm,
}

impl AlertConfirmView {
    pub fn new(proposal: AlertProposal, confirm: Confirm) -> Arc<Self> {
        let language = proposal.language;
        let buttons = vec![
            Button::new(say!(language, "Confirm", "Confirmar"), ButtonStyle::Primary),
            Button::new(say!(language, "Cancel", "Cancelar"), ButtonStyle::Secondary),
        ];
        let refusal = say!(
            language,
            "Only the person who asked can confirm this.",
            "Só quem pediu pode confirmar isto."
        );
        let requester_id = proposal.person.platform_user_id;
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, refusal, CONFIRM_WINDOW, buttons),
            proposal,
            confirm,
        })
    }

    async fn create(&self) -> String {
        let person = &self.proposal.person;
        match (self.confirm)(self.proposal.clone()).await {
            Ok(note) => note,
            // The press is answered whatever happened.
            Err(error) => {
                tracing::error!(%person, ?error, "alerts.confirm_failed");
                say!(
                    self.proposal.language,
                    "I couldn't create those just now. Nothing was saved; ask again in a moment.",
                    "Não consegui criar agora. Nada foi salvo; peça de novo em instantes.",
                )
            }
        }
    }
}

#[async_trait]
impl Prompt for AlertConfirmView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()> {
        if !self.base.settle() {
            return Ok(());
        }
        let note = if index == CONFIRM {
            self.create().await
        } else {
            tracing::info!(person = %self.proposal.person, "alerts.cancelled");
            say!(
                self.proposal.language,
                "Cancelled. Nothing was created.",
                "Cancelado. Nada foi criado."
            )
        };
        redraw(press, note, self, "alerts.confirmation_not_redrawn").await?;
        Ok(())
    }

    async fn expired(&self) {
        let note = say!(
            self.proposal.language,
            "This request timed out and nothing was created. Ask again if you still want it.",
            "Este pedido expirou e nada foi criado. Peça de novo se ainda quiser.",
        );
        if self.base.retire(note).await.is_err() {
            tracing::info!("alerts.expiry_not_shown");
        }
    }
}

/// The prompt as a reply to a mention or a DM, where it was asked.
pub async fn reply_with_confirmation(
    outbox: &Outbox,
    message: &ChatMessage,
    proposal: AlertProposal,
    confirm: Confirm,
) -> Rest<()> {
    let body = Body::text(&proposal.text);
    let view = AlertConfirmView::new(proposal, confirm);
    let shown: Arc<dyn View> = view.clone();
    view.base
        .sent_as(outbox.reply(message, body, Some(shown)).await?);
    Ok(())
}

/// The prompt for `/ask`: ephemeral, so only the asker ever sees it.
///
/// `/ask` deferred publicly before it knew this was an alert request, and the first follow-up takes
/// that deferral's visibility. So the public "thinking" message is deleted first; the follow-up
/// after that is a message of its own, and ephemeral.
pub async fn follow_up_with_confirmation(
    interaction: &Interaction,
    proposal: AlertProposal,
    confirm: Confirm,
) -> Rest<()> {
    let body = Body::text(&proposal.text);
    let view = AlertConfirmView::new(proposal, confirm);
    let shown: Arc<dyn View> = view.clone();
    view.base
        .sent_as(interaction.follow_up_privately(body, Some(shown)).await?);
    Ok(())
}

// --- the listing --------------------------------------------------------------------

fn state_name(alert: &PositionAlert, language: AlertLanguage) -> String {
    match alert.state {
        AlertState::Unknown => say!(language, "not read yet", "ainda não lido"),
        AlertState::InRange => say!(language, "in range", "dentro da faixa"),
        AlertState::NearEdge => {
            say!(language, "near the range edge", "perto da borda da faixa")
        }
        AlertState::OutOfRange => say!(language, "out of range", "fora da faixa"),
        AlertState::Closed => say!(language, "closed", "fechada"),
        AlertState::Ok => say!(language, "above the limit", "acima do limite"),
        AlertState::Below if alert.kind == AlertKind::Price => {
            say!(language, "below the level", "abaixo do nível")
        }
        AlertState::Below => say!(language, "below the limit", "abaixo do limite"),
        AlertState::NoDebt => say!(language, "no debt", "sem dívida"),
        AlertState::Above => say!(language, "above the level", "acima do nível"),
    }
}

/// The last figure read, where it says more than the state: the health factor, or the price.
fn reading(alert: &PositionAlert, language: AlertLanguage) -> String {
    match (alert.kind, alert.last_value) {
        (AlertKind::AaveHealth, Some(value)) => format!(", HF {}", number(value, language)),
        (AlertKind::Price, Some(value)) => {
            let value = dollars(value, language);
            say!(language, ", now {value}", ", agora {value}")
        }
        _ => String::new(),
    }
}

fn state(alert: &PositionAlert, language: AlertLanguage) -> String {
    let (state, reading) = (state_name(alert, language), reading(alert, language));
    let since = relative_time(alert.state_since);
    say!(
        language,
        "{state}{reading} since {since}",
        "{state}{reading} desde {since}"
    )
}

fn stopped_reason(reason: &str, language: AlertLanguage) -> &str {
    match (language, reason) {
        (AlertLanguage::Portuguese, "position closed") => "posição fechada",
        (AlertLanguage::Portuguese, "direct messages are closed") => {
            "suas mensagens diretas estão fechadas"
        }
        (_, "") => "-",
        _ => reason,
    }
}

fn last_checked(at: Option<DateTime<Utc>>, language: AlertLanguage) -> String {
    match at.map(relative_time) {
        Some(at) => say!(language, "last checked {at}", "última verificação {at}"),
        None => say!(language, "not checked yet", "ainda não verificado"),
    }
}

/// Whether it is working, so silence is legible, as `/schedule list` does.
fn status(alert: &PositionAlert, language: AlertLanguage) -> String {
    if !alert.active() {
        let reason = stopped_reason(&alert.disabled_reason, language);
        return say!(language, "stopped - {reason}", "parado - {reason}");
    }
    let count = alert.consecutive_failures;
    if count >= FAILING_AFTER {
        return say!(
            language,
            "failing: {count} reads in a row could not be made",
            "com falha: {count} leituras seguidas não puderam ser feitas",
        );
    }
    let checked = last_checked(alert.last_checked_at, language);
    match alert.last_fired_at.map(relative_time) {
        Some(at) => say!(
            language,
            "{checked} · last message {at}",
            "{checked} · última mensagem {at}"
        ),
        None => checked,
    }
}

pub fn alert_listing(alerts: &[PositionAlert], language: AlertLanguage) -> String {
    if alerts.is_empty() {
        return none(language);
    }
    let count = alerts.len();
    let mut lines = vec![say!(
        language,
        "**Your alerts ({count}):**",
        "**Seus alertas ({count}):**"
    )];
    for alert in alerts {
        let (label, state) = (alert_label(alert, language), state(alert, language));
        lines.push(format!("**{}** - {label} - {state}", alert.id));
        lines.push(format!("  {}", status(alert, language)));
    }
    lines.push(say!(
        language,
        "-# `/alert delete` stops one.",
        "-# `/alert delete` remove um."
    ));
    lines.join("\n")
}

fn none(language: AlertLanguage) -> String {
    say!(
        language,
        "You have no alerts. Ask me, for example: `tell me when my LP goes out of range`, `warn me \
         when my LP is within 5% of the range edge`, `alert me if my health factor drops below \
         1.3` or `alert me when BTC goes above 100k`.",
        "Você não tem alertas. Me peça, por exemplo: `me avise quando minha posição sair da \
         faixa`, `me avise quando minha posição estiver a 3% da borda`, `me avisa se o health \
         factor cair abaixo de 1,3` ou `me avisa quando o BTC passar de 100k`.",
    )
}

pub fn deleted(language: AlertLanguage) -> String {
    say!(
        language,
        "Deleted. I won't watch that any more.",
        "Apagado. Não vou mais acompanhar isso."
    )
}

/// The same sentence whether the alert is somebody else's or does not exist.
pub fn not_yours(language: AlertLanguage) -> String {
    say!(
        language,
        "I don't have an alert with that number for you. `/alert list` shows yours.",
        "Não tenho um alerta com esse número para você. `/alert list` mostra os seus.",
    )
}

pub fn unavailable(language: AlertLanguage) -> String {
    say!(
        language,
        "I can't manage alerts here - the feature isn't switched on for this deployment.",
        "Não consigo gerenciar alertas aqui - o recurso não está ligado nesta instalação.",
    )
}
