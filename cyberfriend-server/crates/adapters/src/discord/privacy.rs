//! What `/privacy` says: everything held about the person, and what is kept.
//!
//! Two views of one report. In a server channel the reply is private to the person and shows counts
//! and fact kinds only: it is rendered from [`InventorySummary`], which has no field that could carry
//! a value. In a direct message it shows the values. Both state how long questions and answers are
//! recorded, that admins can read them, and what survives [Delete everything...]; every period comes
//! from [`RetentionFacts`]. The trace count is "at least": older traces carry no asker.
//!
//! [Delete everything...] deletes nothing itself. It shows what is deleted, what is kept and what each
//! of the two choices means, then two buttons, each of which asks for a typed word before anything
//! happens. A person already opted out gets only the first: erasing never lifts an opt-out.
//!
//! Discord caps a message at 2000 characters, so the report is sent as embeds, one per section, split
//! over as many messages ("pages") as the embed limits need.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        fact_replies::{label, shown_line},
        feature_requests::status_label,
        language::Language,
        privacy::{PrivacyReport, RetentionFacts},
    },
    domain::chain::SUFFIX_CHARS,
    ports::{
        feature_requests::RequestStatus,
        privacy::{
            ArchivedChannel, ErasureMode, ErasureRequest, HeldAlert, HeldKey, HeldTask, HeldToken,
            Inventory, InventorySummary, MediaCounts, MemoryCounts, NotificationSetting,
        },
        schedules::TaskOutcome,
    },
    pytext,
};

use super::{
    interactions::Interaction,
    outbound::{Body, Button, ButtonStyle, Embed, Form, TextInput},
    rest::Rest,
    schedule_replies::outcome_label,
    ui::FormView,
    views::{Call, Prompt, RequesterOnly},
    wording::say,
};

/// How long [Send me the details] stays live under the channel reply.
pub const DETAILS_WINDOW: Duration = Duration::from_secs(300);

/// Under Discord's 4096 per embed description, leaving room for "and N more".
pub const EMBED_DESCRIPTION_CHARS: usize = 4000;

/// Under Discord's 6000 across one message's embeds.
pub const MESSAGE_EMBED_CHARS: usize = 5500;

/// Discord's limit of embeds on one message.
pub const MESSAGE_EMBEDS: usize = 10;

/// How much of a question, task or suggestion the DM view shows.
const LISTED_TEXT_CHARS: usize = 100;

// --- the texts around the report ----------------------------------------------------------

pub fn intro_channel(language: Language) -> String {
    say!(
        language,
        "Here's what I hold about you. Only you can see this. Values are shown only in a direct \
         message: press the button to get the details there.",
        "Isto é o que eu guardo sobre você. Só você vê esta mensagem. Os valores só aparecem em \
         mensagem direta: aperte o botão para recebê-los lá.",
    )
}

pub fn intro_direct(language: Language) -> String {
    say!(
        language,
        "Here's everything I hold about you.",
        "Isto é tudo o que eu guardo sobre você.",
    )
}

pub fn unavailable(language: Language) -> String {
    say!(
        language,
        "I can't show what I hold about you here - this deployment has no storage for it.",
        "Não consigo mostrar o que guardo sobre você aqui - esta instalação não tem onde guardar.",
    )
}

fn details_reply(sent: bool, language: Language) -> String {
    if sent {
        say!(
            language,
            "Sent the details to your direct messages.",
            "Mandei os detalhes na sua mensagem direta.",
        )
    } else {
        say!(
            language,
            "I couldn't message you. Open a direct message with me and use `/privacy` there.",
            "Não consegui te mandar mensagem. Abra uma mensagem direta comigo e use `/privacy` lá.",
        )
    }
}

fn not_yours(language: Language) -> String {
    say!(
        language,
        "Only the person who asked can get these details.",
        "Só quem pediu pode receber estes detalhes.",
    )
}

// --- sections ---------------------------------------------------------------------------------

/// One embed: a title and its lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub lines: Vec<String>,
}

impl Section {
    pub fn new(title: impl Into<String>, lines: Vec<String>) -> Self {
        Self {
            title: title.into(),
            lines,
        }
    }

    /// With "None." when there is nothing to list.
    fn listing(title: String, lines: Vec<String>, language: Language) -> Self {
        if lines.is_empty() {
            return Self::new(title, vec![say!(language, "None.", "Nenhum.")]);
        }
        Self::new(title, lines)
    }

    /// The lines, cut to fit one embed, saying how many were left out.
    pub fn description(&self, language: Language) -> String {
        let mut kept: Vec<String> = Vec::new();
        let mut used = 0;
        for (index, line) in self.lines.iter().enumerate() {
            let length = pytext::len(line) + 1;
            if used + length > EMBED_DESCRIPTION_CHARS {
                let count = self.lines.len() - index;
                kept.push(say!(language, "…and {count} more.", "…e mais {count}."));
                break;
            }
            kept.push(line.clone());
            used += length;
        }
        kept.join("\n")
    }

    fn embed(&self, language: Language) -> Embed {
        Embed {
            title: self.title.clone(),
            description: self.description(language),
        }
    }
}

fn clip(value: &str) -> String {
    let flat = pytext::collapse(value);
    if pytext::len(&flat) <= LISTED_TEXT_CHARS {
        flat
    } else {
        format!("{}…", pytext::head(&flat, LISTED_TEXT_CHARS - 1))
    }
}

/// The titles, in the order the sections are shown.
#[derive(Clone, Copy)]
enum Title {
    Facts,
    Memory,
    Tasks,
    Alerts,
    Notifications,
    Voice,
    Media,
    Suggestions,
    Tokens,
    Keys,
    Archive,
    Traces,
    Accounts,
    Kept,
}

fn title(of: Title, language: Language) -> String {
    let (english, portuguese) = match of {
        Title::Facts => ("Personal details", "Dados pessoais"),
        Title::Memory => ("Remembered conversation", "Conversa lembrada"),
        Title::Tasks => ("Scheduled questions", "Perguntas agendadas"),
        Title::Alerts => ("Alerts", "Alertas"),
        Title::Notifications => ("Notifications", "Notificações"),
        Title::Voice => ("Voice and audio", "Voz e áudio"),
        Title::Media => ("Attachments", "Anexos"),
        Title::Suggestions => ("Suggestions", "Sugestões"),
        Title::Tokens => ("Access tokens", "Tokens de acesso"),
        Title::Keys => ("Connected app keys", "Chaves de apps conectados"),
        Title::Archive => ("Archived messages", "Mensagens arquivadas"),
        Title::Traces => (
            "Questions and answers recorded",
            "Perguntas e respostas registradas",
        ),
        Title::Accounts => ("Linked accounts", "Contas vinculadas"),
        Title::Kept => (
            "Kept even when your data is deleted",
            "Mantido mesmo quando seus dados são apagados",
        ),
    };
    say!(language, "{english}", "{portuguese}")
}

// --- sections shown in both views ----------------------------------------------------------------

fn notifications(setting: NotificationSetting, language: Language) -> Section {
    let mut lines = vec![match setting.enabled {
        Some(true) => say!(
            language,
            "Direct messages about things asked of you: on.",
            "Mensagens diretas sobre o que pedem a você: ligadas.",
        ),
        None => say!(
            language,
            "Direct messages about things asked of you: on (you never changed it).",
            "Mensagens diretas sobre o que pedem a você: ligadas (você nunca mudou).",
        ),
        Some(false) => say!(
            language,
            "Direct messages about things asked of you: off.",
            "Mensagens diretas sobre o que pedem a você: desligadas.",
        ),
    }];
    let count = setting.queued;
    if count != 0 {
        lines.push(say!(
            language,
            "Waiting to be sent: {count}.",
            "Esperando envio: {count}."
        ));
    }
    Section::new(title(Title::Notifications, language), lines)
}

fn voice(seconds: i64, language: Language) -> Section {
    let minutes = format!("{:.1}", seconds as f64 / 60.0);
    let minutes = minutes.trim_end_matches('0').trim_end_matches('.');
    let line = say!(
        language,
        "{minutes} minutes of your audio transcribed this month.",
        "{minutes} minutos do seu áudio transcritos este mês.",
    );
    Section::new(title(Title::Voice, language), vec![line])
}

fn archived_line(archived: &ArchivedChannel, language: Language) -> String {
    let (channel, count) = (archived.channel.platform_channel_id, archived.messages);
    if count == 1 {
        say!(
            language,
            "<#{channel}>: 1 message",
            "<#{channel}>: 1 mensagem"
        )
    } else {
        say!(
            language,
            "<#{channel}>: {count} messages",
            "<#{channel}>: {count} mensagens"
        )
    }
}

fn archive(archiving: bool, archived: &[ArchivedChannel], language: Language) -> Section {
    let mut lines = vec![if archiving {
        say!(
            language,
            "I archive your messages in the channels I cover.",
            "Eu arquivo suas mensagens nos canais que cubro.",
        )
    } else {
        say!(
            language,
            "You've opted out: I don't archive, remember or trace anything you send.",
            "Você optou por sair: não arquivo, não lembro e não registro nada do que você manda.",
        )
    }];
    lines.extend(
        archived
            .iter()
            .map(|channel| archived_line(channel, language)),
    );
    if archived.is_empty() {
        lines.push(say!(
            language,
            "No messages of yours are archived in channels you can read.",
            "Nenhuma mensagem sua está arquivada em canais que você pode ler.",
        ));
    }
    Section::new(title(Title::Archive, language), lines)
}

fn traces(count: i64, retention: &RetentionFacts, language: Language) -> Section {
    let days = retention.trace_retention_days;
    let mut lines = vec![if retention.tracing {
        say!(
            language,
            "Your questions to me and my answers are recorded for up to {days} days, and admins \
             can read them.",
            "Suas perguntas para mim e minhas respostas ficam registradas por até {days} dias, e \
             os administradores podem lê-las.",
        )
    } else {
        say!(
            language,
            "I don't record your questions and answers in this deployment.",
            "Não registro suas perguntas e respostas nesta instalação.",
        )
    }];
    if retention.tracing || count != 0 {
        lines.push(say!(
            language,
            "Recorded now: at least {count} of your questions.",
            "Registradas agora: pelo menos {count} perguntas suas.",
        ));
    }
    Section::new(title(Title::Traces, language), lines)
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    let first = chars.next().map(char::to_uppercase);
    let rest = chars.as_str().to_lowercase();
    first.into_iter().flatten().chain(rest.chars()).collect()
}

fn accounts(platforms: &[String], language: Language) -> Section {
    let named: Vec<String> = platforms.iter().map(|name| capitalized(name)).collect();
    let lines = if named.is_empty() {
        Vec::new()
    } else {
        vec![named.join(", ")]
    };
    Section::listing(title(Title::Accounts, language), lines, language)
}

/// What survives a deletion, with the backup period as configured.
pub fn kept_section(retention: &RetentionFacts, language: Language) -> Section {
    let memory_days = retention.memory_retention_days;
    let backups = match retention.backup_retention_days {
        Some(days) => say!(
            language,
            "Database backups, until they age out after {days} days.",
            "Backups do banco de dados, até expirarem depois de {days} dias.",
        ),
        None => say!(
            language,
            "No database backups are kept, so nothing stays behind in one.",
            "Não são mantidos backups do banco de dados, então nada fica guardado em um.",
        ),
    };
    let lines = [
        say!(
            language,
            "A minimal record of you: an internal id, your account ids, when you deleted your data \
             and, if you chose it, that I must not archive you - so nothing from before is archived \
             again. Your name and preferences are cleared.",
            "Um registro mínimo seu: um id interno, os ids das suas contas, quando você apagou seus \
             dados e, se você escolheu, que eu não devo arquivar você - para que nada de antes seja \
             arquivado de novo. Seu nome e suas preferências são apagados.",
        ),
        say!(
            language,
            "Entries in the admin change log that refer to you. That log can't be edited.",
            "Registros no histórico de alterações dos administradores que citam você. Esse \
             histórico não pode ser editado.",
        ),
        backups,
        say!(
            language,
            "A CyberdyneAuth account, if you link one: it can't be deleted from here yet.",
            "Uma conta CyberdyneAuth, se você vincular uma: ela ainda não pode ser apagada por aqui.",
        ),
        say!(
            language,
            "Other people's messages that mention you. Only my index of the mention goes.",
            "Mensagens de outras pessoas que citam você. Só o meu índice da menção é apagado.",
        ),
        say!(
            language,
            "Other people's remembered answers, which may paraphrase what you said. They expire \
             within {memory_days} days.",
            "Respostas lembradas de outras pessoas, que podem parafrasear o que você disse. Elas \
             expiram em até {memory_days} dias.",
        ),
        say!(
            language,
            "Messages I already sent on Discord.",
            "Mensagens que eu já mandei no Discord.",
        ),
        say!(
            language,
            "An anonymous total of voice minutes for each month, with nothing tying it to you: it \
             keeps the monthly limit true.",
            "Um total anônimo de minutos de voz de cada mês, sem nada que o ligue a você: ele \
             mantém o limite mensal correto.",
        ),
    ];
    let lines = lines.iter().map(|line| format!("• {line}")).collect();
    Section::new(title(Title::Kept, language), lines)
}

fn memory_counts(
    memory: &MemoryCounts,
    retention: &RetentionFacts,
    language: Language,
) -> Vec<String> {
    let (direct, channel) = (memory.direct_turns, memory.channel_turns);
    let summaries = memory.direct_summaries + memory.channel_summaries;
    let days = retention.memory_retention_days;
    vec![
        say!(
            language,
            "{direct} questions and answers in direct messages, {channel} in server channels, and \
             {summaries} summaries of older ones.",
            "{direct} perguntas e respostas em mensagens diretas, {channel} em canais do servidor, \
             e {summaries} resumos das mais antigas.",
        ),
        say!(
            language,
            "Deleted after {days} days, or now with `/forget`.",
            "Apagado depois de {days} dias, ou agora com `/forget`.",
        ),
    ]
}

fn media_count(count: i64, language: Language) -> String {
    say!(
        language,
        "{count} on your archived messages in channels you can read.",
        "{count} nas suas mensagens arquivadas em canais que você pode ler.",
    )
}

// --- the channel view: counts and kinds ----------------------------------------------------------

/// The server-channel view. Takes the summary, so no value can reach it.
pub fn channel_sections(
    summary: &InventorySummary,
    retention: &RetentionFacts,
    language: Language,
) -> Vec<Section> {
    let kinds: Vec<_> = summary
        .fact_kinds
        .iter()
        .map(|kind| label(*kind, language))
        .collect();
    let kinds = kinds.join(", ");
    let facts = if kinds.is_empty() {
        Vec::new()
    } else {
        vec![say!(language, "Saved: {kinds}.", "Salvos: {kinds}.")]
    };
    let counted = |of, count: usize| Section::new(title(of, language), vec![format!("{count}.")]);
    let memory = memory_counts(&summary.memory, retention, language);
    vec![
        Section::listing(title(Title::Facts, language), facts, language),
        Section::new(title(Title::Memory, language), memory),
        counted(Title::Tasks, summary.tasks),
        counted(Title::Alerts, summary.alerts),
        notifications(summary.notifications, language),
        voice(summary.voice_seconds_this_month, language),
        Section::new(
            title(Title::Media, language),
            vec![media_count(summary.media, language)],
        ),
        counted(Title::Suggestions, summary.suggestions),
        counted(Title::Tokens, summary.tokens),
        counted(Title::Keys, summary.keys),
        archive(summary.archiving, &summary.archived, language),
        traces(summary.traces, retention, language),
        accounts(&summary.platforms, language),
        kept_section(retention, language),
    ]
}

// --- the direct-message view: values ---------------------------------------------------------------

fn task_state(task: &HeldTask, language: Language) -> anyhow::Result<String> {
    if task.disabled {
        return Ok(say!(language, "stopped", "parada"));
    }
    let Some(outcome) = &task.last_outcome else {
        return Ok(say!(language, "not run yet", "ainda não rodou"));
    };
    let outcome = TaskOutcome::parse(outcome)
        .ok_or_else(|| anyhow::anyhow!("'{outcome}' is not a valid TaskOutcome"))?;
    Ok(outcome_label(outcome, language))
}

fn task_line(task: &HeldTask, language: Language) -> anyhow::Result<String> {
    let (id, hours, question) = (task.id, task.interval_hours, clip(&task.question));
    let state = task_state(task, language)?;
    Ok(say!(
        language,
        "**{id}** - every {hours}h - {question} ({state})",
        "**{id}** - a cada {hours}h - {question} ({state})",
    ))
}

fn alert_kind(kind: &str, language: Language) -> String {
    match kind {
        "lp_range" => say!(language, "LP range", "faixa de LP"),
        "aave_health" => say!(language, "Aave health factor", "health factor do Aave"),
        "price" => say!(language, "price", "preço"),
        other => other.to_owned(),
    }
}

fn alert_line(alert: &HeldAlert, language: Language) -> String {
    let named = [&alert.chain, &alert.asset].into_iter().flatten();
    let mut parts: Vec<String> = named.filter(|part| !part.is_empty()).cloned().collect();
    if let Some(address) = alert
        .address
        .as_deref()
        .filter(|address| !address.is_empty())
    {
        parts.push(format!("`…{}`", pytext::tail(address, SUFFIX_CHARS)));
    }
    let head = format!("**{}** - {}", alert.id, alert_kind(&alert.kind, language));
    if parts.is_empty() {
        head
    } else {
        format!("{head} - {}", parts.join(" "))
    }
}

fn media_kind(kind: &str, language: Language) -> String {
    match kind {
        "voice" => say!(language, "voice notes", "mensagens de voz"),
        "audio" => say!(language, "audio files", "arquivos de áudio"),
        "image" => say!(language, "images", "imagens"),
        other => other.to_owned(),
    }
}

fn media_lines(media: &MediaCounts, language: Language) -> Vec<String> {
    let mut lines = vec![media_count(media.total(), language)];
    if !media.by_kind.is_empty() {
        let counted = media.by_kind.iter();
        let kinds: Vec<_> = counted
            .map(|(kind, count)| format!("{count} {}", media_kind(kind, language)))
            .collect();
        let (kinds, text) = (kinds.join(", "), media.with_text);
        lines.push(say!(
            language,
            "{kinds}; {text} of them transcribed or described.",
            "{kinds}; {text} deles transcritos ou descritos.",
        ));
    }
    lines
}

fn memory_section(
    inventory: &Inventory,
    retention: &RetentionFacts,
    language: Language,
) -> Section {
    let mut lines = memory_counts(&inventory.memory, retention, language);
    if !inventory.recent_questions.is_empty() {
        lines.push(say!(
            language,
            "Your latest questions:",
            "Suas últimas perguntas:"
        ));
        lines.extend(
            inventory
                .recent_questions
                .iter()
                .map(|q| format!("• {}", clip(q))),
        );
    }
    Section::new(title(Title::Memory, language), lines)
}

fn suggestion_line(id: i64, body: &str, status: &str, language: Language) -> String {
    let known = RequestStatus::parse(status);
    let shown = known.map_or(status, |status| status_label(status, language));
    format!("**#{id}** - {shown} - {}", clip(body))
}

fn token_line(token: &HeldToken, language: Language) -> String {
    let named = token.label.clone().filter(|label| !label.is_empty());
    let label = named.unwrap_or_else(|| say!(language, "(no label)", "(sem nome)"));
    let created = token.issued_at.date_naive();
    say!(
        language,
        "{label} - created {created}",
        "{label} - criado em {created}"
    )
}

/// The last four characters only: the key itself is never read back here.
fn key_line(key: &HeldKey, language: Language) -> String {
    let (service, last4) = (&key.service, &key.last4);
    let connected = key.connected_at.date_naive();
    say!(
        language,
        "{service}: key ending `{last4}`, connected {connected}. Removed by `/forget`.",
        "{service}: chave terminando em `{last4}`, conectada em {connected}. Removida com \
         `/forget`.",
    )
}

/// The direct-message view, with values. Fails on a task whose outcome is none we know.
pub fn direct_sections(
    inventory: &Inventory,
    retention: &RetentionFacts,
    language: Language,
) -> anyhow::Result<Vec<Section>> {
    let listing = |of, lines| Section::listing(title(of, language), lines, language);
    let facts = inventory
        .facts
        .iter()
        .map(|f| shown_line(f.kind, &f.value, language));
    let tasks = inventory.tasks.iter().map(|task| task_line(task, language));
    let alerts = inventory
        .alerts
        .iter()
        .map(|alert| alert_line(alert, language));
    let suggested = inventory.suggestions.iter();
    let suggestions = suggested.map(|s| suggestion_line(s.id, &s.text, &s.status, language));
    let tokens = inventory
        .tokens
        .iter()
        .map(|token| token_line(token, language));
    let keys = inventory.keys.iter().map(|key| key_line(key, language));
    Ok(vec![
        listing(Title::Facts, facts.collect()),
        memory_section(inventory, retention, language),
        listing(Title::Tasks, tasks.collect::<anyhow::Result<_>>()?),
        listing(Title::Alerts, alerts.collect()),
        notifications(inventory.notifications, language),
        voice(inventory.voice_seconds_this_month, language),
        Section::new(
            title(Title::Media, language),
            media_lines(&inventory.media, language),
        ),
        listing(Title::Suggestions, suggestions.collect()),
        listing(Title::Tokens, tokens.collect()),
        listing(Title::Keys, keys.collect()),
        archive(inventory.archiving, &inventory.archived, language),
        traces(inventory.traces, retention, language),
        accounts(&inventory.platforms, language),
        kept_section(retention, language),
    ])
}

// --- pages ---------------------------------------------------------------------------------------

/// The sections as embeds, split over messages within Discord's limits.
pub fn pages(sections: &[Section], language: Language) -> Vec<Vec<Embed>> {
    let mut out = Vec::new();
    let mut page: Vec<Embed> = Vec::new();
    let mut used = 0;
    for section in sections {
        let embed = section.embed(language);
        let size = embed.size();
        let full = page.len() >= MESSAGE_EMBEDS || used + size > MESSAGE_EMBED_CHARS;
        if full && !page.is_empty() {
            out.push(std::mem::take(&mut page));
            used = 0;
        }
        used += size;
        page.push(embed);
    }
    out.push(page);
    out
}

pub fn channel_pages(report: &PrivacyReport, language: Language) -> Vec<Vec<Embed>> {
    let summary = report.inventory.summary();
    pages(
        &channel_sections(&summary, &report.retention, language),
        language,
    )
}

pub fn direct_pages(report: &PrivacyReport, language: Language) -> anyhow::Result<Vec<Vec<Embed>>> {
    let sections = direct_sections(&report.inventory, &report.retention, language)?;
    Ok(pages(&sections, language))
}

// --- the button that sends the details -------------------------------------------------------------

/// Reads the report again when the button is pressed, so the DM is current.
pub type Details = Call<(), PrivacyReport>;

/// Runs the erasure for the person who pressed, and returns the finished request.
pub type Erase = Call<ErasureMode, ErasureRequest>;

/// What [Delete everything...] needs, bound when the reply is built.
#[derive(Clone)]
pub struct EraseOffer {
    pub erase: Erase,
    pub retention: RetentionFacts,
    /// False for a person already opted out: they get one button, and the confirmation and the reply
    /// say they stay out.
    pub archiving: bool,
}

/// The view under a `/privacy` reply: [Send me the details], [Delete everything...], or both.
pub struct PrivacyView {
    base: RequesterOnly,
    language: Language,
    details: Option<Details>,
    erase: Option<EraseOffer>,
}

impl PrivacyView {
    /// Under the channel reply. [Delete everything...] only when the process can erase.
    pub fn with_details(
        requester_id: i64,
        language: Language,
        details: Details,
        erase: Option<EraseOffer>,
    ) -> Arc<Self> {
        let send = say!(language, "Send me the details", "Me mande os detalhes");
        let mut buttons = vec![Button::new(send, ButtonStyle::Primary)];
        buttons.extend(erase.as_ref().map(|_| delete_entry(language)));
        Self::build(requester_id, language, buttons, Some(details), erase)
    }

    /// Under the direct-message reply: [Delete everything...] alone.
    pub fn delete_only(requester_id: i64, language: Language, offer: EraseOffer) -> Arc<Self> {
        Self::build(
            requester_id,
            language,
            vec![delete_entry(language)],
            None,
            Some(offer),
        )
    }

    fn build(
        requester_id: i64,
        language: Language,
        buttons: Vec<Button>,
        details: Option<Details>,
        erase: Option<EraseOffer>,
    ) -> Arc<Self> {
        let refusal = not_yours(language);
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, refusal, DETAILS_WINDOW, buttons),
            language,
            details,
            erase,
        })
    }

    async fn send_details(
        self: Arc<Self>,
        index: usize,
        details: &Details,
        press: &Interaction,
    ) -> anyhow::Result<()> {
        // A deferred update: the message the button is on stays the original response, so the button
        // can be taken away once the DM is out.
        press.defer(false, false).await?;
        let pages = direct_pages(&details(()).await?, self.language)?;
        let sent = match send_direct(press, pages).await {
            Ok(()) => true,
            Err(error) if error.is_refusal() => {
                tracing::info!(user_id = press.user_id(), "privacy.details.dm_refused");
                false
            }
            Err(error) => return Err(error.into()),
        };
        if sent {
            self.clone().retire_button(index, press).await?;
        }
        let note = details_reply(sent, self.language);
        press.follow_up(Body::text(note), true, None).await?;
        Ok(())
    }

    /// Only this button goes: [Delete everything...] beside it stays live.
    async fn retire_button(self: Arc<Self>, index: usize, press: &Interaction) -> Rest<()> {
        self.base.disable(index);
        if self.base.all_disabled() {
            self.base.stop();
        }
        match press.edit_original(Body::default(), Some(self)).await {
            Err(error) if error.is_refusal() => {
                tracing::info!("privacy.details.button_not_disabled");
                Ok(())
            }
            edited => edited,
        }
    }

    /// Shows the choice, deletes nothing.
    async fn show_choice(&self, offer: &EraseOffer, press: &Interaction) -> anyhow::Result<()> {
        let language = self.language;
        let text = format!(
            "{}\n\n{}",
            erase_confirm(language),
            erase_choices(offer.archiving, language)
        );
        let kept = kept_section(&offer.retention, language).embed(language);
        let view = ErasureChoiceView::new(
            self.base.requester_id(),
            language,
            offer.erase.clone(),
            offer.archiving,
        );
        // Deferred, then a follow-up: the choice is a message of its own, which its two buttons are
        // stored against.
        press.defer(true, true).await?;
        press
            .follow_up(Body::text(text).with_embeds(vec![kept]), true, Some(view))
            .await?;
        Ok(())
    }
}

async fn send_direct(press: &Interaction, pages: Vec<Vec<Embed>>) -> Rest<()> {
    for embeds in pages {
        press
            .send_direct(Body::default().with_embeds(embeds), None)
            .await?;
    }
    Ok(())
}

#[async_trait]
impl Prompt for PrivacyView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()> {
        const FIRST: usize = 0;
        match (&self.details, &self.erase) {
            (Some(details), _) if index == FIRST => {
                let details = details.clone();
                self.send_details(index, &details, press).await
            }
            (_, Some(offer)) => self.show_choice(offer, press).await,
            _ => Ok(()),
        }
    }
}

// --- delete everything --------------------------------------------------------------------------

/// How long the two delete buttons, and the typed confirmation, stay live.
pub const ERASE_CHOICE_WINDOW: Duration = Duration::from_secs(120);

const MAX_WORD_CHARS: u16 = 20;

/// The word the person types, in their language.
pub fn confirm_word(language: Language) -> String {
    say!(language, "DELETE", "APAGAR")
}

fn delete_entry(language: Language) -> Button {
    let label = say!(language, "Delete everything…", "Apagar tudo…");
    Button::new(label, ButtonStyle::Danger)
}

pub fn erase_confirm(language: Language) -> String {
    say!(
        language,
        "**Delete everything I hold about you?**\nThis deletes your archived messages and their \
         attachments, your personal details, remembered conversation, scheduled questions, alerts, \
         notifications, suggestions, access tokens, connected app keys and voice usage records, and \
         schedules your recorded questions for deletion. **It can't be undone.**",
        "**Apagar tudo o que eu guardo sobre você?**\nIsso apaga suas mensagens arquivadas e os \
         anexos delas, seus dados pessoais, a conversa lembrada, perguntas agendadas, alertas, \
         notificações, sugestões, tokens de acesso, chaves de apps conectados e registros de uso de \
         voz, e agenda a exclusão das suas perguntas registradas. **Não dá para desfazer.**",
    )
}

pub fn erase_choices(archiving: bool, language: Language) -> String {
    if !archiving {
        return say!(
            language,
            "You're already opted out: CyberFriend doesn't archive your messages, remember facts \
             and conversations, answer voice questions or trace your questions, and that stays so \
             after this.",
            "Você já está fora: o CyberFriend não arquiva suas mensagens, não lembra fatos e \
             conversas, não responde perguntas por voz nem registra suas perguntas, e isso continua \
             assim depois disto.",
        );
    }
    say!(
        language,
        "**Delete everything**: you can keep using CyberFriend. New messages are archived as usual; \
         nothing from before now is re-imported.\n**Delete everything and stop archiving me**: \
         CyberFriend will also stop archiving your messages, remembering facts and conversations, \
         answering voice questions and tracing your questions.",
        "**Apagar tudo**: você pode continuar usando o CyberFriend. Mensagens novas são arquivadas \
         normalmente; nada de antes de agora é importado de novo.\n**Apagar tudo e parar de me \
         arquivar**: o CyberFriend também para de arquivar suas mensagens, de lembrar fatos e \
         conversas, de responder perguntas por voz e de registrar suas perguntas.",
    )
}

/// What happens from now on. Erasing does not lift an opt-out, so for someone already out the first
/// choice says so.
fn after_erasure(mode: ErasureMode, archiving: bool, language: Language) -> String {
    match (mode, archiving) {
        (ErasureMode::EraseAndOptOut, _) => say!(
            language,
            "I've also stopped archiving your messages, remembering facts and conversations, \
             answering voice questions and tracing your questions.",
            "Também parei de arquivar suas mensagens, de lembrar fatos e conversas, de responder \
             perguntas por voz e de registrar suas perguntas.",
        ),
        (ErasureMode::Erase, true) => say!(
            language,
            "You can keep using CyberFriend. New messages are archived as usual; nothing from \
             before now is re-imported.",
            "Você pode continuar usando o CyberFriend. Mensagens novas são arquivadas normalmente; \
             nada de antes de agora é importado de novo.",
        ),
        (ErasureMode::Erase, false) => say!(
            language,
            "You stay opted out: I still don't archive your messages, remember facts and \
             conversations, answer voice questions or trace your questions.",
            "Você continua fora: eu continuo sem arquivar suas mensagens, lembrar fatos e \
             conversas, responder perguntas por voz ou registrar suas perguntas.",
        ),
    }
}

/// What was deleted, what is scheduled, and what happens from now on. `archiving` is whether the
/// person was archived before.
pub fn erasure_reply(request: &ErasureRequest, language: Language, archiving: bool) -> String {
    let counts = &request.counts;
    let count = |english: &str, portuguese: &str, count: i64| {
        let what = say!(language, "{english}", "{portuguese}");
        format!("{what}: {count}")
    };
    let messages = counts.messages;
    let lines = [
        say!(
            language,
            "Messages in channels you can read: {messages}, and any of yours in other channels",
            "Mensagens em canais que você pode ler: {messages}, e as suas em outros canais",
        ),
        count("Attachments on them", "Anexos nelas", counts.media),
        count("Personal details", "Dados pessoais", counts.facts),
        count(
            "Remembered questions, answers and summaries",
            "Perguntas, respostas e resumos lembrados",
            counts.memory,
        ),
        count("Scheduled questions", "Perguntas agendadas", counts.tasks),
        count("Alerts", "Alertas", counts.alerts),
        count("Suggestions", "Sugestões", counts.suggestions),
        count("Access tokens", "Tokens de acesso", counts.tokens),
        count(
            "Connected app keys",
            "Chaves de apps conectados",
            counts.keys,
        ),
        say!(
            language,
            "your voice usage records (the minutes stay only in an anonymous monthly total)",
            "seus registros de uso de voz (os minutos ficam só num total mensal anônimo)",
        ),
    ];
    let mut reply = vec![say!(language, "Done. I deleted:", "Pronto. Eu apaguei:")];
    reply.extend(lines.iter().map(|line| format!("• {line}")));
    let traces = counts.traces;
    reply.push(say!(
        language,
        "Your recorded questions scheduled for deletion from the trace store: at least {traces}.",
        "Suas perguntas registradas agendadas para exclusão do registro: pelo menos {traces}.",
    ));
    reply.push(after_erasure(request.mode, archiving, language));
    reply.join("\n")
}

/// The two buttons: delete everything, or delete everything and leave. A person already opted out gets
/// the first alone: they have already left.
pub struct ErasureChoiceView {
    base: RequesterOnly,
    language: Language,
    erase: Erase,
    archiving: bool,
}

impl ErasureChoiceView {
    pub fn new(requester_id: i64, language: Language, erase: Erase, archiving: bool) -> Arc<Self> {
        let all = say!(language, "Delete everything", "Apagar tudo");
        let mut buttons = vec![Button::new(all, ButtonStyle::Danger)];
        if archiving {
            let leave = say!(
                language,
                "Delete everything and stop archiving me",
                "Apagar tudo e parar de me arquivar",
            );
            buttons.push(Button::new(leave, ButtonStyle::Danger));
        }
        let refusal = not_yours(language);
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, refusal, ERASE_CHOICE_WINDOW, buttons),
            language,
            erase,
            archiving,
        })
    }
}

#[async_trait]
impl Prompt for ErasureChoiceView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()> {
        const MODES: [ErasureMode; 2] = [ErasureMode::Erase, ErasureMode::EraseAndOptOut];
        if let Some(mode) = MODES.get(index) {
            press
                .show_form(Arc::new(ConfirmErasureForm::new(*mode, self)))
                .await?;
        }
        Ok(())
    }
}

/// The typed confirmation. Anything but the exact word deletes nothing.
struct ConfirmErasureForm {
    form: Form,
    mode: ErasureMode,
    word: String,
    choice: Arc<ErasureChoiceView>,
}

impl ConfirmErasureForm {
    fn new(mode: ErasureMode, choice: Arc<ErasureChoiceView>) -> Self {
        let language = choice.language;
        let word = confirm_word(language);
        let input = TextInput {
            label: say!(
                language,
                "Type {word} to confirm",
                "Digite {word} para confirmar"
            ),
            placeholder: Some(word.clone()),
            max_length: MAX_WORD_CHARS,
        };
        Self {
            form: Form::new(say!(language, "Delete everything", "Apagar tudo"), input),
            mode,
            word,
            choice,
        }
    }
}

#[async_trait]
impl FormView for ConfirmErasureForm {
    fn form(&self) -> &Form {
        &self.form
    }

    fn timeout(&self) -> Duration {
        ERASE_CHOICE_WINDOW
    }

    async fn submitted(self: Arc<Self>, typed: &str, answer: &Interaction) -> anyhow::Result<()> {
        let (language, word) = (self.choice.language, &self.word);
        if pytext::strip(typed) != word {
            tracing::info!(mode = self.mode.as_str(), "privacy.erase.wrong_word");
            let note = say!(
                language,
                "That wasn't {word}, so nothing was deleted.",
                "Isso não foi {word}, então nada foi apagado.",
            );
            answer.reply(Body::text(note), true).await?;
            return Ok(());
        }
        // One erasure per confirmation: the buttons that led here stop now.
        self.choice.base.stop();
        answer.defer(true, true).await?;
        let request = (self.choice.erase)(self.mode).await?;
        let reply = erasure_reply(&request, language, self.choice.archiving);
        answer.follow_up(Body::text(reply), true, None).await?;
        Ok(())
    }

    async fn failed(&self, answer: &Interaction, error: &anyhow::Error) {
        tracing::error!(mode = self.mode.as_str(), %error, "privacy.erase.failed");
        let note = say!(
            self.choice.language,
            "Something went wrong partway. If the deletion had started, I'll finish it within a few \
             minutes; use `/privacy` to check.",
            "Algo deu errado no meio. Se a exclusão já tinha começado, eu termino em alguns \
             minutos; use `/privacy` para conferir.",
        );
        let shown = if answer.is_answered() {
            answer.follow_up(Body::text(note), true, None).await.is_ok()
        } else {
            answer.reply(Body::text(note), true).await.is_ok()
        };
        if !shown {
            tracing::info!("privacy.erase.failure_not_shown");
        }
    }
}
