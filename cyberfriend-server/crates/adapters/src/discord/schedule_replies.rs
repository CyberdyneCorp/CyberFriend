//! What `/schedule` says, in English or Portuguese.
//!
//! The language comes from the question when there is one, otherwise from the caller.
use cyberfriend_core::{
    app::{language::Language, schedules::CreateRefusal},
    ports::schedules::{MAX_INTERVAL_HOURS, MIN_INTERVAL_HOURS, ScheduledTask, TaskOutcome},
};

use super::{formatting::relative_time, wording::say};

/// What a run did, as its owner reads it.
pub fn outcome_label(outcome: TaskOutcome, language: Language) -> String {
    match outcome {
        TaskOutcome::Reported => say!(
            language,
            "found something and messaged you",
            "encontrou algo e te avisou"
        ),
        TaskOutcome::Nothing => say!(language, "found nothing", "não encontrou nada"),
        TaskOutcome::Failed => say!(language, "failed", "falhou"),
        TaskOutcome::Closed => say!(
            language,
            "couldn't reach your direct messages",
            "não conseguiu te mandar mensagem direta"
        ),
    }
}

pub fn created_message(
    result: &Result<ScheduledTask, CreateRefusal>,
    language: Language,
) -> String {
    match result {
        Ok(task) => created(task, language),
        Err(CreateRefusal::IntervalOutOfRange) => {
            let (low, high) = (MIN_INTERVAL_HOURS, MAX_INTERVAL_HOURS);
            say!(
                language,
                "I can ask between every **{low}h** and every **{high}h**.",
                "Posso perguntar de **{low}h** em **{low}h** até a cada **{high}h**.",
            )
        }
        Err(CreateRefusal::EmptyQuestion) => {
            say!(language, "Tell me what to ask.", "Me diga o que perguntar.")
        }
        // Its own sentence: told they are at the cap, somebody with no tasks at all would be told
        // that they had too many.
        Err(CreateRefusal::UnknownPerson) => say!(
            language,
            "I need to have talked with you once before I can ask things for you. Send me any \
             question, then try again.",
            "Preciso ter conversado com você uma vez antes de perguntar coisas por você. Me mande \
             qualquer pergunta e tente de novo.",
        ),
        Err(CreateRefusal::AtCap) => say!(
            language,
            "You've reached the number of scheduled questions I can keep for one person. Delete one \
             with `/schedule delete` first.",
            "Você chegou ao limite de perguntas agendadas que guardo por pessoa. Apague uma com \
             `/schedule delete` antes.",
        ),
    }
}

fn created(task: &ScheduledTask, language: Language) -> String {
    let (hours, start) = (task.interval_hours, relative_time(task.next_run_at));
    say!(
        language,
        "Done. I'll ask that every **{hours}h**, starting {start}.\nI'll only message you when I \
         find something, so silence means nothing new. `/schedule list` shows when each one last \
         ran.",
        "Pronto. Vou perguntar isso a cada **{hours}h**, começando {start}.\nSó te mando mensagem \
         quando encontrar algo, então silêncio quer dizer nada de novo. `/schedule list` mostra \
         quando cada uma rodou.",
    )
}

pub fn schedule_listing(tasks: &[ScheduledTask], language: Language) -> String {
    if tasks.is_empty() {
        return say!(
            language,
            "You have no scheduled questions. `/schedule create` sets one up.\nI'll only message \
             you when there's something to say.",
            "Você não tem perguntas agendadas. `/schedule create` cria uma.\nSó te mando mensagem \
             quando houver algo a dizer.",
        );
    }
    let count = tasks.len();
    let mut lines = vec![say!(
        language,
        "**Your scheduled questions ({count}):**",
        "**Suas perguntas agendadas ({count}):**",
    )];
    for task in tasks {
        let (id, hours, question) = (task.id, task.interval_hours, &task.question);
        lines.push(say!(
            language,
            "**{id}** - every {hours}h - {question}",
            "**{id}** - a cada {hours}h - {question}",
        ));
        lines.push(format!("  {}", task_state(task, language)));
    }
    lines.join("\n")
}

/// When it last ran and what happened, so silence is legible.
pub fn task_state(task: &ScheduledTask, language: Language) -> String {
    if !task.active() {
        let reason = Some(task.disabled_reason.as_str()).filter(|reason| !reason.is_empty());
        let reason = reason.unwrap_or("disabled");
        return say!(language, "stopped - {reason}", "parada - {reason}");
    }
    let next = relative_time(task.next_run_at);
    let Some(last_run_at) = task.last_run_at else {
        return say!(
            language,
            "not run yet - first {next}",
            "ainda não rodou - primeira {next}"
        );
    };
    let when = relative_time(last_run_at);
    let outcome = outcome_label(task.last_outcome.unwrap_or(TaskOutcome::Nothing), language);
    say!(
        language,
        "last ran {when}, {outcome} - next {next}",
        "rodou {when}, {outcome} - próxima {next}",
    )
}

pub fn deleted(language: Language) -> String {
    say!(
        language,
        "Stopped. I won't ask that again.",
        "Parada. Não vou mais perguntar isso.",
    )
}

/// The same sentence whether the task is somebody else's or does not exist: two sentences would
/// reveal which task numbers are real.
pub fn not_yours(language: Language) -> String {
    say!(
        language,
        "I don't have a scheduled task with that number for you. `/schedule list` shows yours.",
        "Não tenho uma pergunta agendada com esse número para você. `/schedule list` mostra as suas.",
    )
}

pub fn unavailable(language: Language) -> String {
    say!(
        language,
        "I can't manage scheduled tasks here - the feature isn't switched on for this deployment.",
        "Não consigo gerenciar perguntas agendadas aqui - o recurso não está ligado nesta \
         instalação.",
    )
}
