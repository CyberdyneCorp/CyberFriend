//! What a person takes back: `/forget` erases their conversation, `/resolve` corrects what we said was
//! asked of them.
use cyberfriend_core::{
    app::{
        ask::{CorrectionRequest, ForgetRequest, conversation_location},
        asks::model::{AskKind, AskStatus, CorrectionOutcome, CorrectionResolution, ReportedAsk},
    },
    domain::identity::PersonRef,
    ports::memory::MemoryPurge,
    pytext,
};
use serde_json::json;

use super::{
    super::{interactions::Interaction, rendering::clip},
    Bot,
    commands::Invocation,
    tell,
};

/// The longest label or value of a choice. Discord rejects all choices over one that is longer.
const MAX_CHOICE_CHARS: usize = 100;
/// The most choices Discord shows.
const MAX_CORRECTABLE: usize = 25;

pub const MEMORY_UNAVAILABLE: &str =
    "I don't keep conversation history here, so there's nothing to forget.";

/// One sentence for "no such ask" and "not yours": apart, they would answer for any key somebody
/// tried whether an ask exists in a channel they cannot read.
pub const CORRECTION_REFUSED: &str =
    "I can't close that one. Either there's no such ask, or it isn't yours to close.";

// --- /forget -----------------------------------------------------------------------------

/// Names the place exactly as a question asked there does, or the conversation it remembered would
/// not be found, and reported as erased.
pub fn forget_request(
    requester: PersonRef,
    channel_id: Option<i64>,
    in_guild: bool,
    everywhere: bool,
) -> ForgetRequest {
    let location = (!everywhere).then(|| {
        let location_id = channel_id.unwrap_or(requester.platform_user_id);
        let direct = !(in_guild && channel_id.is_some());
        conversation_location(&requester, location_id, direct)
    });
    ForgetRequest {
        requester,
        location,
    }
}

pub fn forgotten_note(purge: &MemoryPurge, everywhere: bool) -> &'static str {
    if everywhere {
        // Whatever the counts: this deletes what was remembered about the person too, which they do
        // not cover, so "nothing to forget" could be false.
        "Done. I've forgotten what you asked me everywhere, and anything you asked me to remember \
         about you."
    } else if purge.turns == 0 && purge.summaries == 0 {
        "There was nothing to forget in this conversation."
    } else {
        "Done. I've forgotten what you asked me in this conversation."
    }
}

// --- /resolve ------------------------------------------------------------------------------

/// What a chosen outcome means on the record, and the reply once it is there. "Not mine" and "never a
/// request" are both us having been wrong; only the wording keeps them apart.
fn correction(said: &str) -> anyhow::Result<(CorrectionResolution, &'static str)> {
    use CorrectionResolution::{Done, NotApplicable};
    Ok(match said {
        "done" => (Done, "Marked done. It won't come up again."),
        "not_mine" => (
            NotApplicable,
            "Noted — not yours. I won't raise it against you again.",
        ),
        "not_a_request" => (
            NotApplicable,
            "Noted — not a request. I won't raise it again.",
        ),
        _ => anyhow::bail!("no outcome is called {said:?}"),
    })
}

/// One line that tells an ask from the others in the menu.
///
/// A model wrote the text and somebody chose the name, so both are flattened: a line break would make
/// two entries of one, and the second would read as ours.
pub fn ask_label(item: &ReportedAsk) -> String {
    let ask = &item.ask;
    let (who, text) = (&item.requester_display, &ask.text);
    let body = match ask.kind {
        AskKind::Commitment => format!("you said you would {text}"),
        AskKind::Request => format!("{who} asked you to {text}"),
        AskKind::Question => format!("{who} asked you {text}"),
    };
    let stale = if ask.status == AskStatus::Stale {
        " (stale)"
    } else {
        ""
    };
    let day = ask.asked_at.format("%Y-%m-%d");
    clip(
        &pytext::collapse(&format!("{day}: {body}{stale}")),
        MAX_CHOICE_CHARS,
    )
}

impl Bot {
    pub(super) async fn forget(
        &self,
        interaction: &Interaction,
        scope: &str,
    ) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let everywhere = scope == "everywhere";
        let request = forget_request(
            interaction.person(),
            interaction.channel_id,
            !interaction.is_direct(),
            everywhere,
        );
        let purge = self.asks.forget(&request).await?;
        let note = purge.map_or(MEMORY_UNAVAILABLE, |purge| {
            forgotten_note(&purge, everywhere)
        });
        let mut note = note.to_owned();
        // Everywhere, or in the direct messages the key was given in.
        if everywhere || interaction.is_direct() {
            note = self.forget_keys(interaction.user_id(), note).await?;
        }
        tell(interaction, note).await
    }

    pub(super) async fn resolve(
        &self,
        interaction: &Interaction,
        invocation: &Invocation<'_>,
    ) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let (resolution, applied) = correction(invocation.text("outcome")?)?;
        let request = CorrectionRequest {
            // Not from the key, which is only something this person typed or picked.
            actor: interaction.person(),
            ask_key: invocation.text("ask")?.to_owned(),
            resolution,
        };
        let reply = match self.asks.correct(&request).await? {
            CorrectionOutcome::Applied => applied,
            CorrectionOutcome::NotAddressee | CorrectionOutcome::UnknownAsk => CORRECTION_REFUSED,
        };
        tell(interaction, reply).await
    }

    /// Offers the caller their own outstanding asks while they type. A convenience, not the check:
    /// whatever comes back is checked again when the correction is written.
    pub(super) async fn complete(
        &self,
        interaction: &Interaction,
        invocation: &Invocation<'_>,
    ) -> anyhow::Result<()> {
        let Some(("ask", typed)) = invocation.being_typed() else {
            anyhow::bail!("nothing is suggested for {:?}", invocation.path);
        };
        let person = interaction.person();
        let found = self.asks.correctable(&person, MAX_CORRECTABLE).await?;
        let typed = pytext::casefold(pytext::strip(typed));
        let choices: Vec<_> = found
            .iter()
            .filter(|item| pytext::len(&item.ask.key) <= MAX_CHOICE_CHARS)
            .map(|item| (ask_label(item), json!(item.ask.key)))
            .filter(|(label, _)| pytext::casefold(label).contains(&typed))
            .collect();
        interaction.suggest(&choices).await?;
        Ok(())
    }
}
