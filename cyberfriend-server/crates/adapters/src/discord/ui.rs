//! Messages with buttons, and the forms they open, kept until they are answered or run out.
//!
//! What discord.py's view store does. A press is looked up by the message it was made on, then among
//! the persistent views, whose ids stay the same across restarts. Every admitted press starts the
//! time again. A view that is stopped or has run out reaches nothing, and Discord tells the person
//! that the interaction failed.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use tokio::{sync::Notify, time::Instant};

use super::{
    interactions::Interaction,
    outbound::{Body, Button, Form},
};

/// How long a view lives, and whether it still does.
#[derive(Debug)]
pub struct ViewState {
    timeout: Option<Duration>,
    ended: AtomicBool,
    expires: Mutex<Option<Instant>>,
    timed: AtomicBool,
    stopped: Notify,
}

impl ViewState {
    /// `None` for a view that never runs out, which has to be registered to outlive the process.
    pub fn new(timeout: Option<Duration>) -> Self {
        Self {
            timeout,
            ended: AtomicBool::new(false),
            expires: Mutex::default(),
            timed: AtomicBool::new(false),
            stopped: Notify::new(),
        }
    }

    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// Presses reach the view no more. False if it had already ended.
    pub fn stop(&self) -> bool {
        let first = !self.ended.swap(true, Ordering::SeqCst);
        self.stopped.notify_one();
        first
    }

    pub fn has_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    fn restart(&self) {
        *lock(&self.expires) = self.timeout.map(|timeout| Instant::now() + timeout);
    }

    /// Waits until the time is up; false if the view was stopped first.
    async fn run_out(&self) -> bool {
        loop {
            let at = lock(&self.expires).unwrap_or_else(Instant::now);
            if self.has_ended() {
                return false;
            }
            if at <= Instant::now() {
                return self.stop();
            }
            tokio::select! {
                () = tokio::time::sleep_until(at) => {}
                () = self.stopped.notified() => {}
            }
        }
    }
}

/// Buttons under a message, and what they do.
#[async_trait]
pub trait View: Send + Sync {
    fn state(&self) -> &ViewState;

    /// The buttons as they are now, disabled ones included.
    fn buttons(&self) -> Vec<Button>;

    /// Whether this person may press anything here. One who may not is told so here.
    async fn admits(&self, _press: &Interaction) -> bool {
        true
    }

    async fn pressed(self: Arc<Self>, custom_id: &str, press: &Interaction) -> anyhow::Result<()>;

    /// The time ran out without an answer.
    async fn expired(&self) {}
}

/// A form somebody was shown.
#[async_trait]
pub trait FormView: Send + Sync {
    fn form(&self) -> &Form;

    fn timeout(&self) -> Duration;

    async fn submitted(self: Arc<Self>, typed: &str, answer: &Interaction) -> anyhow::Result<()>;

    /// `submitted` failed. The form stays, as discord.py leaves it.
    async fn failed(&self, _answer: &Interaction, error: &anyhow::Error) {
        tracing::error!(?error, "discord.form_failed");
    }
}

/// Fills in the buttons of a view that goes with a message.
pub(super) fn dressed(body: Body, view: Option<&Arc<dyn View>>) -> Body {
    match view {
        Some(view) => body.with_buttons(view.buttons()),
        None => body,
    }
}

#[derive(Default)]
pub struct Views {
    by_message: Mutex<HashMap<i64, Arc<dyn View>>>,
    persistent: Mutex<Vec<Arc<dyn View>>>,
    forms: Mutex<HashMap<String, Arc<dyn FormView>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn owns(view: &Arc<dyn View>, custom_id: &str) -> bool {
    view.buttons()
        .iter()
        .any(|button| button.custom_id == custom_id)
}

impl Views {
    /// Answers the buttons of `view` on any message, those sent by an earlier process included.
    pub fn register(&self, view: Arc<dyn View>) {
        let buttons = view.buttons();
        let mut persistent = lock(&self.persistent);
        let known = |view: &Arc<dyn View>| buttons.iter().any(|b| owns(view, &b.custom_id));
        if !persistent.iter().any(known) {
            persistent.push(view);
        }
    }

    /// Answers the buttons of `view` on one message, and starts its time.
    pub fn watch(self: &Arc<Self>, message_id: i64, view: Arc<dyn View>) {
        let state = view.state();
        if state.has_ended() {
            return;
        }
        if state.timeout.is_none() {
            self.register(view);
            return;
        }
        state.restart();
        let timed = state.timed.swap(true, Ordering::SeqCst);
        lock(&self.by_message).insert(message_id, view.clone());
        if !timed {
            let views = self.clone();
            tokio::spawn(async move {
                let ran_out = view.state().run_out().await;
                views.forget(&view);
                if ran_out {
                    view.expired().await;
                }
            });
        }
    }

    fn forget(&self, ended: &Arc<dyn View>) {
        lock(&self.by_message).retain(|_, view| !Arc::ptr_eq(view, ended));
    }

    pub(super) fn open_form(self: &Arc<Self>, form: Arc<dyn FormView>) {
        let id = form.form().custom_id.clone();
        let timeout = form.timeout();
        lock(&self.forms).insert(id.clone(), form);
        let views = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            lock(&views.forms).remove(&id);
        });
    }

    /// How long the view on a message has from its last press on. `None` if nothing answers there.
    pub fn timeout_on(&self, message_id: i64) -> Option<Duration> {
        let views = lock(&self.by_message);
        let live = views
            .get(&message_id)
            .filter(|view| !view.state().has_ended())?;
        live.state().timeout
    }

    fn find(&self, message_id: Option<i64>, custom_id: &str) -> Option<Arc<dyn View>> {
        let on_message = message_id.and_then(|id| lock(&self.by_message).get(&id).cloned());
        on_message.filter(|view| owns(view, custom_id)).or_else(|| {
            let persistent = lock(&self.persistent);
            persistent
                .iter()
                .find(|view| owns(view, custom_id))
                .cloned()
        })
    }

    /// Hands a press to its view and waits until it has been dealt with.
    pub(super) async fn press(&self, custom_id: &str, press: &Interaction) {
        let message_id = press.message.as_ref().map(|message| message.id);
        let Some(view) = self.find(message_id, custom_id) else {
            return;
        };
        if view.state().has_ended() || !view.admits(press).await {
            return;
        }
        view.state().restart();
        if let Err(error) = view.pressed(custom_id, press).await {
            tracing::error!(?error, "discord.view_failed");
        }
    }

    /// Hands what was typed to its form and waits until it has been dealt with.
    pub(super) async fn submit(&self, custom_id: &str, typed: &str, answer: &Interaction) {
        let Some(form) = lock(&self.forms).get(custom_id).cloned() else {
            return;
        };
        match form.clone().submitted(typed, answer).await {
            Ok(()) => {
                lock(&self.forms).remove(custom_id);
            }
            Err(error) => form.failed(answer, &error).await,
        }
    }
}
