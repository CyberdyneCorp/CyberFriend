//! What a person set up to run later: scheduled questions, alerts, and whether they may be messaged.
//!
//! Whose they are is the account that ran the command. No option names a person, so managing somebody
//! else's cannot even be asked for. Every reply is private: what somebody is watching is theirs to
//! announce. "Not yours" and "no such number" are one sentence, or trying numbers would show which
//! exist.
use cyberfriend_core::app::personal_keys::mentions_key;

use super::{
    super::{
        alerts::{self, alert_listing, locale_language},
        interactions::Interaction,
        schedule_replies::{self, created_message, schedule_listing},
    },
    Bot,
    commands::Invocation,
    tell,
};

pub const NOTIFICATIONS_UNAVAILABLE: &str =
    "Notifications aren't configured on this deployment, so there's nothing to turn on or off.";
pub const NOTIFICATIONS_TURNED_OFF: &str = "Done — I won't message you about things people ask of \
    you. `/notifications on` brings them back.";
pub const NOTIFICATIONS_TURNED_ON: &str = "Done — I'll message you when someone asks you for \
    something. `/notifications off` stops it again.";

impl Bot {
    // --- /schedule ----------------------------------------------------------------------

    pub(super) async fn create_schedule(
        &self,
        interaction: &Interaction,
        invocation: &Invocation<'_>,
    ) -> anyhow::Result<()> {
        let question = invocation.text("question")?;
        if mentions_key(question) {
            // It would be stored, and asked again every few hours.
            return self.take_key(interaction, question).await;
        }
        interaction.defer(true, true).await?;
        let language = self.caller_language(interaction, question).await;
        let Some(schedules) = &self.features.schedules else {
            return tell(interaction, schedule_replies::unavailable(language)).await;
        };
        // Any interval too long to be a number here is out of range just the same.
        let hours = i32::try_from(invocation.integer("every_hours")?).unwrap_or(i32::MAX);
        // Stored with links, so that tomorrow's run is asked about a channel and not about a word.
        let question = self.link_channel_names(question);
        let created = schedules
            .create(&interaction.person(), &question, hours, (self.clock)())
            .await?;
        tell(interaction, created_message(&created, language)).await
    }

    pub(super) async fn list_schedules(&self, interaction: &Interaction) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let language = self.caller_language(interaction, "").await;
        let Some(schedules) = &self.features.schedules else {
            return tell(interaction, schedule_replies::unavailable(language)).await;
        };
        let tasks = schedules.list_for(&interaction.person()).await?;
        tell(interaction, schedule_listing(&tasks, language)).await
    }

    pub(super) async fn delete_schedule(
        &self,
        interaction: &Interaction,
        task_id: i64,
    ) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let language = self.caller_language(interaction, "").await;
        let Some(schedules) = &self.features.schedules else {
            return tell(interaction, schedule_replies::unavailable(language)).await;
        };
        let deleted = schedules.delete(&interaction.person(), task_id).await?;
        let reply = if deleted {
            schedule_replies::deleted(language)
        } else {
            schedule_replies::not_yours(language)
        };
        tell(interaction, reply).await
    }

    // --- /alert -------------------------------------------------------------------------

    pub(super) async fn list_alerts(&self, interaction: &Interaction) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let language = locale_language(&interaction.locale);
        let Some(requests) = &self.features.alerts else {
            return tell(interaction, alerts::unavailable(language)).await;
        };
        let own = requests.list_for(&interaction.person()).await?;
        tell(interaction, alert_listing(&own, language)).await
    }

    pub(super) async fn delete_alert(
        &self,
        interaction: &Interaction,
        alert_id: i64,
    ) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let language = locale_language(&interaction.locale);
        let Some(requests) = &self.features.alerts else {
            return tell(interaction, alerts::unavailable(language)).await;
        };
        let reply = if requests.delete(&interaction.person(), alert_id).await? {
            alerts::deleted(language)
        } else {
            alerts::not_yours(language)
        };
        tell(interaction, reply).await
    }

    // --- /notifications -------------------------------------------------------------------

    pub(super) async fn set_notifications(
        &self,
        interaction: &Interaction,
        setting: &str,
    ) -> anyhow::Result<()> {
        interaction.defer(true, true).await?;
        let Some(preferences) = &self.features.notifications else {
            return tell(interaction, NOTIFICATIONS_UNAVAILABLE).await;
        };
        let person = interaction.person();
        if setting == "on" {
            preferences.turn_on(&person).await?;
            return tell(interaction, NOTIFICATIONS_TURNED_ON).await;
        }
        preferences.turn_off(&person).await?;
        tell(interaction, NOTIFICATIONS_TURNED_OFF).await
    }
}
