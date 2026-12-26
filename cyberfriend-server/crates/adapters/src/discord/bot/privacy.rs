//! `/privacy`: what we hold about the caller.
//!
//! In a channel, counts and kinds, with a button that sends the values by direct message. In a direct
//! message, the values. Whoever pressed and whoever is erased is the caller the reply was made for.
use std::sync::Arc;

use cyberfriend_core::app::privacy::{PrivacyReport, PrivacyService};

use super::{
    super::{
        interactions::Interaction,
        outbound::{Body, Embed},
        privacy::{
            Details, EraseOffer, PrivacyView, channel_pages, direct_pages, intro_channel,
            intro_direct, unavailable,
        },
        ui::View,
        views::call,
    },
    Bot, tell,
};

impl Bot {
    pub(super) async fn show_privacy(&self, interaction: &Interaction) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let language = self.caller_language(interaction, "").await;
        let Some(privacy) = &self.features.privacy else {
            return tell(interaction, unavailable(language)).await;
        };
        let report = privacy.report(&interaction.person()).await?;
        let erase = erase_offer(privacy, interaction, &report);
        let user_id = interaction.user_id();
        if interaction.is_direct() {
            let view = erase
                .map(|offer| PrivacyView::delete_only(user_id, language, offer) as Arc<dyn View>);
            let pages = direct_pages(&report, language)?;
            return send_pages(interaction, intro_direct(language), pages, view).await;
        }
        let details = details(privacy, interaction);
        let view = PrivacyView::with_details(user_id, language, details, erase);
        let pages = channel_pages(&report, language);
        send_pages(interaction, intro_channel(language), pages, Some(view)).await
    }
}

fn details(privacy: &Arc<PrivacyService>, interaction: &Interaction) -> Details {
    let (privacy, person) = (privacy.clone(), interaction.person());
    call(move |()| {
        let (privacy, person) = (privacy.clone(), person.clone());
        async move { privacy.report(&person).await }
    })
}

/// What [Delete everything...] does, or `None` where this process cannot erase.
fn erase_offer(
    privacy: &Arc<PrivacyService>,
    interaction: &Interaction,
    report: &PrivacyReport,
) -> Option<EraseOffer> {
    if !privacy.can_erase() {
        return None;
    }
    let (privacy, person) = (privacy.clone(), interaction.person());
    Some(EraseOffer {
        erase: call(move |mode| {
            let (privacy, person) = (privacy.clone(), person.clone());
            async move { privacy.erase(&person, mode).await }
        }),
        retention: report.retention,
        archiving: report.inventory.archiving,
    })
}

/// The introduction and the buttons are on the first page.
async fn send_pages(
    interaction: &Interaction,
    intro: String,
    pages: Vec<Vec<Embed>>,
    view: Option<Arc<dyn View>>,
) -> anyhow::Result<()> {
    let mut first = Some((Body::text(intro), view));
    for embeds in pages {
        let (body, view) = first.take().unwrap_or_default();
        interaction
            .follow_up(body.with_embeds(embeds), true, view)
            .await?;
    }
    Ok(())
}
