//! Feature requests on Discord: what `/suggest`, `/suggestions` and a suggestion written as a
//! message say.
//!
//! A recorded suggestion is acknowledged with its number, a plain statement that the team will see
//! the text and the person's Discord name, and two buttons asking whether to message them when its
//! status changes. No answer means no messages, which is the default.
//!
//! A suggestion written as a message ("tenho uma sugestão: ...") is proposed first, with [Record
//! suggestion] and [No, answer it] for its author alone. Recording it turns the proposal into the
//! acknowledgement `/suggest` gives. Declining it, or letting it expire, answers the message as a
//! question, so no message is ever left without a reply.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        feature_requests::{ContactKind, SubmitResult, status_label},
        language::Language,
    },
    ports::feature_requests::{FeatureRequest, MAX_TEXT_CHARS},
    pytext,
};

use super::{
    interactions::Interaction,
    outbound::{Button, ButtonStyle},
    outbox::Posted,
    views::{Call, Prompt, RequesterOnly, redraw},
    wording::say,
};

/// How long [Record suggestion] [No, answer it] stay live.
pub const PROPOSAL_WINDOW: Duration = Duration::from_secs(120);

/// How long the [Yes] [No] buttons stay live.
pub const NOTIFY_WINDOW: Duration = Duration::from_secs(300);

/// How much of each suggestion `/suggestions` shows, so the reply fits.
pub const LISTED_TEXT_CHARS: usize = 120;

/// The number of a suggestion, as Python prints one that is missing.
fn number(id: Option<i64>) -> String {
    id.map_or_else(|| "None".to_owned(), |id| id.to_string())
}

fn contact(kind: ContactKind, language: Language) -> String {
    match kind {
        ContactKind::Email => say!(language, "an email address", "um endereço de e-mail"),
        ContactKind::Phone => say!(language, "a phone number", "um número de telefone"),
        ContactKind::Wallet => say!(language, "a wallet address", "um endereço de carteira"),
        ContactKind::Contact => say!(language, "your contact details", "seus dados de contato"),
    }
}

/// The reply to a submission. `daily_limit` is how many a person may make.
pub fn submitted_message(result: &SubmitResult, language: Language, daily_limit: i64) -> String {
    match *result {
        SubmitResult::Recorded { request_id } => {
            let id = number(request_id);
            say!(
                language,
                "Recorded as **#{id}**. The team will see your text and your Discord name.\nTell \
                 you when its status changes?",
                "Registrada como **#{id}**. A equipe vai ver o seu texto e o seu nome no \
                 Discord.\nQuer que eu te avise quando o status mudar?",
            )
        }
        SubmitResult::AlreadyRecorded { request_id } => {
            let id = number(request_id);
            say!(
                language,
                "You already suggested that: it's recorded as **#{id}**.",
                "Você já sugeriu isso: está registrada como **#{id}**.",
            )
        }
        SubmitResult::Empty => say!(
            language,
            "Tell me what you'd like me to be able to do.",
            "Me diga o que você gostaria que eu soubesse fazer.",
        ),
        SubmitResult::TooLong => say!(
            language,
            "That's longer than I can keep ({MAX_TEXT_CHARS} characters). Please shorten it.",
            "Isso é mais longo do que consigo guardar ({MAX_TEXT_CHARS} caracteres). Encurte, por \
             favor.",
        ),
        SubmitResult::ContainsContact(kind) => {
            let what = contact(kind, language);
            say!(
                language,
                "I didn't record that: it contains {what}, and the team reads every suggestion. \
                 Please send it again without it.",
                "Não registrei: o texto contém {what}, e a equipe lê todas as sugestões. Mande de \
                 novo sem isso, por favor.",
            )
        }
        SubmitResult::Limited => say!(
            language,
            "You've made {daily_limit} suggestions in the last 24 hours, which is as many as I \
             take. Nothing was recorded; try again tomorrow.",
            "Você já fez {daily_limit} sugestões nas últimas 24 horas, que é o máximo que eu \
             aceito. Nada foi registrado; tente de novo amanhã.",
        ),
        SubmitResult::OptedOut => say!(
            language,
            "You've opted out, so I don't keep anything from you, suggestions included.",
            "Você optou por sair, então não guardo nada seu, nem sugestões.",
        ),
    }
}

pub fn unavailable(language: Language) -> String {
    say!(
        language,
        "I can't take suggestions here - there's no storage for them in this deployment.",
        "Não consigo receber sugestões aqui - esta instalação não tem onde guardá-las.",
    )
}

pub fn notify_on(id: i64, language: Language) -> String {
    say!(
        language,
        "Recorded as **#{id}**. I'll send you a direct message when its status changes.",
        "Registrada como **#{id}**. Te mando uma mensagem direta quando o status mudar.",
    )
}

pub fn notify_off(id: i64, language: Language) -> String {
    say!(
        language,
        "Recorded as **#{id}**. I won't message you about it.",
        "Registrada como **#{id}**. Não vou te mandar mensagens sobre ela.",
    )
}

fn clip(value: &str) -> String {
    if pytext::len(value) <= LISTED_TEXT_CHARS {
        value.to_owned()
    } else {
        format!("{}…", pytext::head(value, LISTED_TEXT_CHARS - 1))
    }
}

pub fn suggestion_listing(requests: &[FeatureRequest], language: Language) -> String {
    if requests.is_empty() {
        return say!(
            language,
            "You haven't suggested anything yet. `/suggest` records an idea.",
            "Você ainda não sugeriu nada. `/suggest` registra uma ideia.",
        );
    }
    let count = requests.len();
    let mut lines = vec![say!(
        language,
        "**Your suggestions ({count}):**",
        "**Suas sugestões ({count}):**"
    )];
    lines.extend(requests.iter().map(|request| {
        let status = status_label(request.status, language);
        format!("**#{}** - {status} - {}", request.id, clip(&request.text))
    }));
    lines.join("\n")
}

fn not_yours(language: Language) -> String {
    say!(
        language,
        "Only the person who made this suggestion can answer this.",
        "Só quem fez esta sugestão pode responder isto.",
    )
}

// --- the notify question ---------------------------------------------------------------

/// Records the answer for one suggestion: its number, and whether to notify.
pub type SetNotify = Call<(i64, bool), bool>;

const YES: usize = 0;

/// [Yes] [No] under an acknowledgement, answerable by its author alone.
pub struct NotifyChoiceView {
    base: RequesterOnly,
    request_id: i64,
    language: Language,
    set_notify: SetNotify,
}

impl NotifyChoiceView {
    pub fn new(
        requester_id: i64,
        request_id: i64,
        language: Language,
        set_notify: SetNotify,
    ) -> Arc<Self> {
        let buttons = vec![
            Button::new(say!(language, "Yes", "Sim"), ButtonStyle::Primary),
            Button::new(say!(language, "No", "Não"), ButtonStyle::Secondary),
        ];
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, not_yours(language), NOTIFY_WINDOW, buttons),
            request_id,
            language,
            set_notify,
        })
    }

    pub fn sent_as(&self, message: Posted) {
        self.base.sent_as(message);
    }
}

#[async_trait]
impl Prompt for NotifyChoiceView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()> {
        if !self.base.settle() {
            return Ok(());
        }
        let note = if index == YES {
            // Stored only on Yes: the column defaults to no messages.
            (self.set_notify)((self.request_id, true)).await?;
            notify_on(self.request_id, self.language)
        } else {
            notify_off(self.request_id, self.language)
        };
        redraw(press, note, self, "suggestions.notify_not_redrawn").await?;
        Ok(())
    }

    /// No answer is No.
    async fn expired(&self) {
        let note = notify_off(self.request_id, self.language);
        if self.base.retire(note).await.is_err() {
            tracing::info!("suggestions.expiry_not_shown");
        }
    }
}

// --- the proposal for a suggestion written as a message -----------------------------------

/// What the proposal does with its message.
#[derive(Clone)]
pub struct ProposalActions {
    /// Stores the proposed suggestion, as `/suggest` would.
    pub record: Call<(), SubmitResult>,
    /// Answers the message as a question, as if it had not been proposed.
    pub answer: Call<(), ()>,
    pub set_notify: SetNotify,
    pub daily_limit: i64,
}

const RECORD: usize = 0;

/// [Record suggestion] [No, answer it] under a proposal, for its author alone.
pub struct SuggestionProposalView {
    base: RequesterOnly,
    language: Language,
    actions: ProposalActions,
}

impl SuggestionProposalView {
    pub fn new(requester_id: i64, language: Language, actions: ProposalActions) -> Arc<Self> {
        let record = say!(language, "Record suggestion", "Registrar sugestão");
        let answer = say!(language, "No, answer it", "Não, responda");
        let buttons = vec![
            Button::new(record, ButtonStyle::Primary),
            Button::new(answer, ButtonStyle::Secondary),
        ];
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, not_yours(language), PROPOSAL_WINDOW, buttons),
            language,
            actions,
        })
    }

    pub fn sent_as(&self, message: Posted) {
        self.base.sent_as(message);
    }

    async fn record(self: Arc<Self>, press: &Interaction) -> anyhow::Result<()> {
        const NOT_REDRAWN: &str = "suggestions.proposal_not_redrawn";
        let language = self.language;
        let result = match (self.actions.record)(()).await {
            Ok(result) => result,
            // The press is answered whatever happened.
            Err(error) => {
                tracing::error!(?error, "suggestions.record_failed");
                redraw(press, failed(language), self, NOT_REDRAWN).await?;
                return Ok(());
            }
        };
        let reply = submitted_message(&result, language, self.actions.daily_limit);
        let SubmitResult::Recorded {
            request_id: Some(id),
        } = result
        else {
            redraw(press, reply, self, NOT_REDRAWN).await?;
            return Ok(());
        };
        let set_notify = self.actions.set_notify.clone();
        let notify = NotifyChoiceView::new(self.base.requester_id(), id, language, set_notify);
        redraw(press, reply, notify.clone(), NOT_REDRAWN).await?;
        if let Some(message) = press.message_posted() {
            notify.sent_as(message);
        }
        Ok(())
    }
}

fn failed(language: Language) -> String {
    say!(
        language,
        "Something went wrong and nothing was recorded. `/suggest` takes it too.",
        "Algo deu errado e nada foi registrado. `/suggest` também registra.",
    )
}

#[async_trait]
impl Prompt for SuggestionProposalView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()> {
        if !self.base.settle() {
            return Ok(());
        }
        if index == RECORD {
            return self.record(press).await;
        }
        let note = say!(
            self.language,
            "Not recorded. Here's the answer instead.",
            "Não registrei. Segue a resposta.",
        );
        redraw(
            press,
            note,
            self.clone(),
            "suggestions.proposal_not_redrawn",
        )
        .await?;
        (self.actions.answer)(()).await
    }

    /// No answer stores nothing, and the message is answered as a question.
    async fn expired(&self) {
        let note = say!(
            self.language,
            "No answer, so I didn't record it. Here's the answer instead.",
            "Sem resposta, então não registrei. Segue a resposta.",
        );
        if self.base.retire(note).await.is_err() {
            tracing::info!("suggestions.proposal_expiry_not_shown");
        }
        if let Err(error) = (self.actions.answer)(()).await {
            tracing::error!(?error, "discord.view_failed");
        }
    }
}
