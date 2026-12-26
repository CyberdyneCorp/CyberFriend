//! `/account create|link`: a CyberdyneAuth account, asked for in a DM.
//!
//! Only in a direct message. Asked in a server channel, the command answers privately that it
//! continues in a DM. The DM shows the exact name, email and language that will be sent, what the
//! invitation means, and that the CyberdyneAuth account outlives `/privacy`'s Delete everything.
//! Nothing is sent until [Confirm], and the reply after it is the same for every outcome the provider
//! can have, because the provider answers the same way for all of them.
//!
//! When the link is made on the web, [`LinkNotices`] DMs "Linked to a***@example.com, not you?
//! [Unlink]". [Unlink] is a persistent button: it works after a restart, and it unlinks whoever
//! presses it, since only they can see their own DM.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        accounts::{
            AccountService, ConsentDraft, LinkAnnouncements, LinkAnnouncer, ProvisioningResult,
        },
        language::Language,
    },
    domain::identity::PersonRef,
    ports::accounts::{LinkCodeVerdict, LinkNotice},
};

use super::{
    formatting::escape_keeping_links,
    interactions::Interaction,
    outbound::{Body, Button, ButtonStyle, Form, TextInput},
    outbox::Outbox,
    rest::Rest,
    ui::{FormView, View, ViewState},
    views::{Call, Prompt, RequesterOnly},
    wording::say,
};

/// How long [Confirm] and [Enter email] stay live.
pub const CONSENT_WINDOW: Duration = Duration::from_secs(600);

/// How long [Link my account] stays live: accepting the invitation takes a while. `/account link`
/// does the same after that.
pub const LINK_BUTTON_WINDOW: Duration = Duration::from_secs(24 * 3600);

/// The persistent [Unlink] button's id. Notices sent by earlier releases carry it, so it never
/// changes.
pub const UNLINK_ID: &str = "cyberfriend:account:unlink";

const MAX_EMAIL_CHARS: u16 = 254;

/// The language to write to somebody in who has not just written something.
pub type PersonLanguage = Call<PersonRef, Language>;

// --- the texts --------------------------------------------------------------------------

fn not_yours(language: Language) -> String {
    say!(
        language,
        "Only the person who asked can use these buttons.",
        "Só quem pediu pode usar estes botões.",
    )
}

pub fn sent_to_dm(language: Language) -> String {
    say!(
        language,
        "I'll continue in a direct message: check your DMs.",
        "Vou continuar por mensagem direta: confira suas DMs.",
    )
}

pub fn dm_closed(language: Language) -> String {
    say!(
        language,
        "I couldn't send you a direct message. Allow direct messages from this server's members and \
         try again.",
        "Não consegui te mandar mensagem direta. Permita mensagens diretas de membros deste \
         servidor e tente de novo.",
    )
}

pub fn limited(retry_at: DateTime<Utc>, language: Language) -> String {
    let when = when(retry_at);
    say!(
        language,
        "You asked for an account recently. You can ask again {when}.",
        "Você pediu uma conta há pouco tempo. Pode pedir de novo {when}.",
    )
}

fn link_limited(retry_at: DateTime<Utc>, language: Language) -> String {
    let when = when(retry_at);
    say!(
        language,
        "You've asked for too many sign-in links today. You can ask again {when}.",
        "Você pediu links de acesso demais hoje. Pode pedir de novo {when}.",
    )
}

pub fn ask_email(language: Language) -> String {
    say!(
        language,
        "To create your CyberdyneAuth account I need the email address it should use, and I don't \
         have one saved for you. Press **Enter email** to type it. I'll show you exactly what will \
         be sent before anything is.",
        "Para criar sua conta CyberdyneAuth preciso do email que ela deve usar, e não tenho nenhum \
         salvo para você. Aperte **Informar email** para digitá-lo. Vou mostrar exatamente o que \
         será enviado antes de enviar.",
    )
}

pub fn requested(language: Language) -> String {
    say!(
        language,
        "If this address doesn't have a CyberdyneAuth account yet, it will receive an invitation. \
         Once you've accepted it, press **Link my account** (or use `/account link`) and I'll DM \
         you a sign-in link.",
        "Se este endereço ainda não tiver uma conta CyberdyneAuth, ele vai receber um convite. \
         Depois de aceitá-lo, aperte **Vincular minha conta** (ou use `/account link`) e eu te \
         mando um link de acesso por DM.",
    )
}

pub fn try_later(language: Language) -> String {
    say!(
        language,
        "CyberdyneAuth couldn't take the request right now. It didn't count toward your limit; try \
         again later.",
        "A CyberdyneAuth não conseguiu receber o pedido agora. Ele não contou no seu limite; tente \
         de novo mais tarde.",
    )
}

fn sign_in_link(url: &str, language: Language) -> String {
    say!(
        language,
        "Here's your sign-in link. It works once, for 15 minutes, in the browser you open it in. \
         Sign in with the email you gave me, and don't share it.\n{url}",
        "Aqui está seu link de acesso. Ele funciona uma vez, por 15 minutos, no navegador em que \
         você abrir. Entre com o email que você me deu, e não o compartilhe.\n{url}",
    )
}

pub fn no_consent(language: Language) -> String {
    say!(
        language,
        "There's no account request to link yet. Use `/account create` first.",
        "Ainda não há pedido de conta para vincular. Use `/account create` antes.",
    )
}

/// The notice about an account linked on the web.
pub fn linked(email: &str, url: &str, language: Language) -> String {
    let email = escape_keeping_links(email);
    say!(
        language,
        "Your Discord account is now linked to the CyberdyneAuth account {email}. You can see your \
         data at {url}\nNot you? Press **Unlink**.",
        "Sua conta do Discord agora está vinculada à conta CyberdyneAuth {email}. Veja seus dados \
         em {url}\nNão foi você? Aperte **Desvincular**.",
    )
}

pub fn unlinked(done: bool, language: Language) -> String {
    if done {
        say!(
            language,
            "Unlinked. That CyberdyneAuth account no longer reaches your data.",
            "Desvinculado. Aquela conta CyberdyneAuth não acessa mais seus dados.",
        )
    } else {
        say!(
            language,
            "No CyberdyneAuth account is linked to you.",
            "Nenhuma conta CyberdyneAuth está vinculada a você.",
        )
    }
}

/// A moment as Discord shows it in each reader's own zone and language.
pub fn when(at: DateTime<Utc>) -> String {
    format!("<t:{}:f>", at.timestamp())
}

/// The consent, with the exact values that will be sent.
pub fn consent_text(draft: &ConsentDraft) -> String {
    let language = draft.language;
    let name = match &draft.name {
        Some(name) => escape_keeping_links(name),
        None => say!(language, "(none)", "(nenhum)"),
    };
    let email = escape_keeping_links(draft.email.as_deref().unwrap_or_default());
    say!(
        language,
        "**Create my CyberdyneAuth account**\nI'll send CyberdyneAuth exactly this, and nothing \
         else about you:\n• Name: {name}\n• Email: {email}\n• Language: English\n\nCyberdyneAuth \
         will email an invitation to that address. The account works only once the invitation is \
         accepted, so nobody gets an account through an address they don't control.\n\nThe \
         CyberdyneAuth account, with this name and email, is **not** deleted by `/privacy` → \
         Delete everything, because CyberdyneAuth can't delete accounts on request yet. To have it \
         deleted, ask a server admin to request its deletion from the CyberdyneAuth team.",
        "**Criar minha conta CyberdyneAuth**\nVou enviar à CyberdyneAuth exatamente isto, e nada \
         mais sobre você:\n• Nome: {name}\n• Email: {email}\n• Idioma: português\n\nA \
         CyberdyneAuth vai mandar um convite para esse endereço. A conta só funciona depois que o \
         convite for aceito, então ninguém ganha uma conta com um endereço que não controla.\n\nA \
         conta CyberdyneAuth, com este nome e email, **não** é apagada pelo `/privacy` → Apagar \
         tudo, porque a CyberdyneAuth ainda não apaga contas a pedido. Para apagá-la, peça a um \
         admin do servidor que solicite a exclusão à equipe da CyberdyneAuth.",
    )
}

pub fn result_text(result: &ProvisioningResult, language: Language) -> String {
    match result {
        ProvisioningResult::Requested => requested(language),
        ProvisioningResult::Limited { retry_at: Some(at) } => limited(*at, language),
        ProvisioningResult::Limited { retry_at: None } | ProvisioningResult::TryLater => {
            try_later(language)
        }
    }
}

// --- sending ----------------------------------------------------------------------------------

/// Sends in the person's DM: the reply itself in a DM, a new message otherwise. False when their
/// direct messages are closed.
async fn send_in_dm(
    interaction: &Interaction,
    content: String,
    view: Option<Arc<dyn View>>,
) -> Rest<bool> {
    if interaction.is_direct() {
        interaction
            .follow_up(Body::text(content), false, view)
            .await?;
        return Ok(true);
    }
    match interaction.send_direct(Body::text(content), view).await {
        Ok(_) => Ok(true),
        Err(error) if error.is_refusal() => {
            tracing::info!(user_id = interaction.user_id(), "accounts.dm_refused");
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

async fn say_privately(interaction: &Interaction, content: String) -> Rest<()> {
    let ephemeral = !interaction.is_direct();
    interaction
        .follow_up(Body::text(content), ephemeral, None)
        .await?;
    Ok(())
}

/// In a channel, says where the rest went.
async fn say_where(interaction: &Interaction, sent: bool, language: Language) -> Rest<()> {
    if interaction.is_direct() {
        return Ok(());
    }
    let note = if sent {
        sent_to_dm(language)
    } else {
        dm_closed(language)
    };
    say_privately(interaction, note).await
}

/// Issues a link code and DMs it, or says why not. The interaction is deferred already.
pub async fn send_link(
    interaction: &Interaction,
    accounts: &AccountService,
    language: Language,
) -> anyhow::Result<()> {
    let issued = accounts.link_code(&interaction.person()).await?;
    if issued.verdict == LinkCodeVerdict::NoConsent {
        say_privately(interaction, no_consent(language)).await?;
        return Ok(());
    }
    let Some(url) = &issued.url else {
        let retry_at = issued.retry_at;
        let retry_at = retry_at.ok_or_else(|| anyhow::anyhow!("a refusal without a time"))?;
        say_privately(interaction, link_limited(retry_at, language)).await?;
        return Ok(());
    };
    let sent = send_in_dm(interaction, sign_in_link(url, language), None).await?;
    say_where(interaction, sent, language).await?;
    Ok(())
}

/// `/account create`, once deferred.
pub async fn create_account(
    interaction: &Interaction,
    accounts: &Arc<AccountService>,
    language: Language,
) -> anyhow::Result<()> {
    let person = interaction.person();
    if let Some(retry_at) = accounts.next_allowed(&person).await? {
        say_privately(interaction, limited(retry_at, language)).await?;
        return Ok(());
    }
    let name = interaction.user.display_name();
    let draft = accounts.draft(&person, name, language).await?;
    let (content, view) = consent_message(interaction.user_id(), draft, accounts.clone());
    let sent = send_in_dm(interaction, content, Some(view)).await?;
    say_where(interaction, sent, language).await?;
    Ok(())
}

// --- the views ----------------------------------------------------------------------------------

/// [Link my account], under the reply to Confirm.
pub struct LinkView {
    base: RequesterOnly,
    language: Language,
    accounts: Arc<AccountService>,
}

impl LinkView {
    pub fn new(requester_id: i64, language: Language, accounts: Arc<AccountService>) -> Arc<Self> {
        let label = say!(language, "Link my account", "Vincular minha conta");
        let buttons = vec![Button::new(label, ButtonStyle::Primary)];
        let refusal = not_yours(language);
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, refusal, LINK_BUTTON_WINDOW, buttons),
            language,
            accounts,
        })
    }
}

#[async_trait]
impl Prompt for LinkView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, _index: usize, press: &Interaction) -> anyhow::Result<()> {
        press.defer(!press.is_direct(), true).await?;
        send_link(press, &self.accounts, self.language).await
    }
}

/// [Unlink] under a link notice. Persistent: it never runs out, has a fixed id, and is registered at
/// startup, so a notice sent before a restart still works.
///
/// It acts on whoever presses it. The notice is in their DM, which nobody else can see, and unlinking
/// only ever takes access away.
pub struct UnlinkView {
    state: ViewState,
    accounts: Arc<AccountService>,
    language_of: PersonLanguage,
    label: String,
}

impl UnlinkView {
    pub fn new(
        accounts: Arc<AccountService>,
        language_of: PersonLanguage,
        language: Language,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: ViewState::new(None),
            accounts,
            language_of,
            label: say!(language, "Unlink", "Desvincular"),
        })
    }
}

#[async_trait]
impl View for UnlinkView {
    fn state(&self) -> &ViewState {
        &self.state
    }

    fn buttons(&self) -> Vec<Button> {
        vec![Button::persistent(
            UNLINK_ID,
            &self.label,
            ButtonStyle::Danger,
        )]
    }

    async fn pressed(self: Arc<Self>, _custom_id: &str, press: &Interaction) -> anyhow::Result<()> {
        press.defer(false, false).await?;
        let person = press.person();
        let language = (self.language_of)(person.clone()).await?;
        let done = self.accounts.unlink(&person).await?;
        take_buttons_away(press, "accounts.unlink.button_not_removed").await?;
        press
            .follow_up(Body::text(unlinked(done, language)), false, None)
            .await?;
        Ok(())
    }
}

async fn take_buttons_away(press: &Interaction, event: &'static str) -> Rest<()> {
    match press
        .edit_original(Body::default().with_buttons(Vec::new()), None)
        .await
    {
        Err(error) if error.is_refusal() => {
            tracing::info!("{event}");
            Ok(())
        }
        edited => edited,
    }
}

/// DMs each person whose account was linked on the web, with [Unlink].
pub struct LinkNotices {
    announcements: LinkAnnouncements,
    accounts: Arc<AccountService>,
    outbox: Arc<Outbox>,
    language_of: PersonLanguage,
}

impl LinkNotices {
    pub fn new(
        announcements: LinkAnnouncements,
        accounts: Arc<AccountService>,
        outbox: Arc<Outbox>,
        language_of: PersonLanguage,
    ) -> Self {
        Self {
            announcements,
            accounts,
            outbox,
            language_of,
        }
    }

    /// Sends the notices that are due; how many are done with.
    pub async fn announce(&self) -> anyhow::Result<usize> {
        self.announcements.announce(self).await
    }

    async fn send(&self, notice: &LinkNotice) -> anyhow::Result<()> {
        let id = notice.person.platform_user_id;
        self.outbox.fetch_user(id).await?;
        let language = (self.language_of)(notice.person.clone()).await?;
        let body = linked(&notice.email_hint, &self.accounts.user_area_url(), language);
        let view = UnlinkView::new(self.accounts.clone(), self.language_of.clone(), language);
        self.outbox
            .send_direct(id, Body::text(body), Some(view))
            .await?;
        Ok(())
    }
}

#[async_trait]
impl LinkAnnouncer for LinkNotices {
    /// True once there is nothing more to do: sent, or the DM is shut.
    async fn tell(&self, notice: &LinkNotice) -> anyhow::Result<bool> {
        let person = &notice.person;
        let Err(error) = self.send(notice).await else {
            return Ok(true);
        };
        match error.downcast_ref::<super::rest::RestError>() {
            Some(refused) if refused.is_forbidden() || refused.is_not_found() => {
                tracing::info!(%person, "accounts.link_notice_undeliverable");
                Ok(true)
            }
            Some(refused) if refused.is_refusal() => {
                tracing::warn!(%person, "accounts.link_notice_failed");
                Ok(false)
            }
            _ => Err(error),
        }
    }
}

const CONFIRM: usize = 0;

/// [Confirm] [Cancel] under the consent text. One press decides.
pub struct ConsentView {
    base: RequesterOnly,
    draft: ConsentDraft,
    accounts: Arc<AccountService>,
}

impl ConsentView {
    pub fn new(requester_id: i64, draft: ConsentDraft, accounts: Arc<AccountService>) -> Arc<Self> {
        let language = draft.language;
        let buttons = vec![
            Button::new(say!(language, "Confirm", "Confirmar"), ButtonStyle::Success),
            Button::new(say!(language, "Cancel", "Cancelar"), ButtonStyle::Secondary),
        ];
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, not_yours(language), CONSENT_WINDOW, buttons),
            draft,
            accounts,
        })
    }
}

#[async_trait]
impl Prompt for ConsentView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, index: usize, press: &Interaction) -> anyhow::Result<()> {
        if !self.base.settle() {
            return Ok(());
        }
        press.defer(false, false).await?;
        take_buttons_away(press, "accounts.consent.buttons_not_removed").await?;
        let language = self.draft.language;
        if index != CONFIRM {
            let note = say!(
                language,
                "Cancelled. Nothing was sent.",
                "Cancelado. Nada foi enviado."
            );
            press.follow_up(Body::text(note), false, None).await?;
            return Ok(());
        }
        let result = self.accounts.confirm(&press.person(), &self.draft).await?;
        let view = (result == ProvisioningResult::Requested).then(|| {
            let view = LinkView::new(self.base.requester_id(), language, self.accounts.clone());
            view as Arc<dyn View>
        });
        press
            .follow_up(Body::text(result_text(&result, language)), false, view)
            .await?;
        Ok(())
    }
}

/// The address, typed. Checked like an email fact, and not saved as one.
struct EmailForm {
    form: Form,
    requester_id: i64,
    draft: ConsentDraft,
    accounts: Arc<AccountService>,
}

#[async_trait]
impl FormView for EmailForm {
    fn form(&self) -> &Form {
        &self.form
    }

    fn timeout(&self) -> Duration {
        CONSENT_WINDOW
    }

    async fn submitted(self: Arc<Self>, typed: &str, answer: &Interaction) -> anyhow::Result<()> {
        let Some(draft) = self.draft.with_email(typed) else {
            let refusal = say!(
                self.draft.language,
                "That doesn't look like an email address, so nothing was sent.",
                "Isso não parece um endereço de email, então nada foi enviado.",
            );
            answer.reply(Body::text(refusal), true).await?;
            return Ok(());
        };
        // Deferred, then a follow-up: the consent is a message of its own, which its buttons are
        // stored against.
        answer.defer(false, true).await?;
        let body = Body::text(consent_text(&draft));
        let view = ConsentView::new(self.requester_id, draft, self.accounts.clone());
        answer.follow_up(body, false, Some(view)).await?;
        Ok(())
    }
}

/// [Enter email], when no email fact is saved.
pub struct EmailPromptView {
    base: RequesterOnly,
    draft: ConsentDraft,
    accounts: Arc<AccountService>,
}

impl EmailPromptView {
    pub fn new(requester_id: i64, draft: ConsentDraft, accounts: Arc<AccountService>) -> Arc<Self> {
        let language = draft.language;
        let label = say!(language, "Enter email", "Informar email");
        let buttons = vec![Button::new(label, ButtonStyle::Primary)];
        Arc::new(Self {
            base: RequesterOnly::new(requester_id, not_yours(language), CONSENT_WINDOW, buttons),
            draft,
            accounts,
        })
    }
}

#[async_trait]
impl Prompt for EmailPromptView {
    fn base(&self) -> &RequesterOnly {
        &self.base
    }

    async fn pressed(self: Arc<Self>, _index: usize, press: &Interaction) -> anyhow::Result<()> {
        let language = self.draft.language;
        let input = TextInput {
            label: "Email".to_owned(),
            placeholder: None,
            max_length: MAX_EMAIL_CHARS,
        };
        let title = say!(language, "Your email address", "Seu endereço de email");
        let form = EmailForm {
            form: Form::new(title, input),
            requester_id: self.base.requester_id(),
            draft: self.draft.clone(),
            accounts: self.accounts.clone(),
        };
        press.show_form(Arc::new(form)).await?;
        Ok(())
    }
}

/// The consent with [Confirm] [Cancel], or the request for an email first.
pub fn consent_message(
    requester_id: i64,
    draft: ConsentDraft,
    accounts: Arc<AccountService>,
) -> (String, Arc<dyn View>) {
    if draft.email.is_none() {
        let text = ask_email(draft.language);
        return (text, EmailPromptView::new(requester_id, draft, accounts));
    }
    (
        consent_text(&draft),
        ConsentView::new(requester_id, draft, accounts),
    )
}
