//! Grouping messages into retrieval units.
//!
//! One Discord message is usually a few words and carries almost no embedding signal, so similarity
//! is computed over *windows*: a thread, or a run of messages uninterrupted by a long silence.
//! Windows are sized in tokens, because characters per token varies enough across emoji, code and
//! languages to push a window past the embedding model's budget without warning.
use std::sync::Arc;

use chrono::TimeDelta;
use indexmap::IndexMap;

use crate::{
    domain::{
        identity::ChannelRef,
        messages::{Message, Window},
    },
    pytext,
};

pub type TokenCounter = Arc<dyn Fn(&str) -> usize + Send + Sync>;

/// Cheap fallback when no tokenizer is configured.
///
/// Conservative on purpose: over-counting splits a window early, which costs a little recall;
/// under-counting silently truncates at the embedding model, which costs content.
pub fn approximate_tokens(text: &str) -> usize {
    (pytext::len(text) / 3).max(1)
}

/// One message as it appears inside a window. Named by display name: a raw snowflake is noise in
/// the embedding and reads as a bug in a citation excerpt.
fn render(message: &Message) -> String {
    if message.author_display.is_empty() {
        format!("{}: {}", message.author.platform_user_id, message.content)
    } else {
        format!("{}: {}", message.author_display, message.content)
    }
}

pub struct WindowBuilder {
    pub max_messages: usize,
    pub max_tokens: usize,
    pub gap: TimeDelta,
    pub count_tokens: TokenCounter,
}

impl Default for WindowBuilder {
    fn default() -> Self {
        Self {
            max_messages: 10,
            max_tokens: 512,
            gap: TimeDelta::minutes(15),
            count_tokens: Arc::new(approximate_tokens),
        }
    }
}

impl WindowBuilder {
    /// Groups a channel's messages into windows, oldest first.
    ///
    /// Threaded messages are grouped by thread rather than interleaved with unrelated channel
    /// activity, since a thread is already a conversation.
    pub fn build(&self, channel: &ChannelRef, messages: &[Message]) -> Vec<Window> {
        let mut visible: Vec<_> = messages.iter().filter(|m| m.is_visible()).collect();
        visible.sort_by_key(|m| (m.created_at, m.platform_message_id));
        let mut windows: Vec<_> = split_by_thread(&visible)
            .into_iter()
            .flat_map(|group| self.split_group(channel, &group))
            .collect();
        windows.sort_by_key(|w| w.starts_at);
        windows
    }

    fn split_group(&self, channel: &ChannelRef, group: &[&Message]) -> Vec<Window> {
        let mut windows = Vec::new();
        let mut current: Vec<&Message> = Vec::new();
        let mut tokens = 0;
        for &message in group {
            let piece = (self.count_tokens)(&render(message));
            if self.closes(&current, tokens + piece, message) {
                windows.extend(make(channel, &current));
                current.clear();
                tokens = 0;
            }
            current.push(message);
            tokens += piece;
        }
        windows.extend(make(channel, &current));
        windows
    }

    /// Whether `next` starts a new window instead of joining `current`.
    fn closes(&self, current: &[&Message], tokens: usize, next: &Message) -> bool {
        current.last().is_some_and(|last| {
            next.created_at - last.created_at > self.gap
                || current.len() >= self.max_messages
                || tokens > self.max_tokens
        })
    }
}

/// Channel-level messages first, then each thread in order of appearance.
fn split_by_thread<'a>(messages: &[&'a Message]) -> Vec<Vec<&'a Message>> {
    let mut groups: IndexMap<Option<i64>, Vec<&Message>> = IndexMap::from([(None, Vec::new())]);
    for message in messages {
        groups.entry(message.thread_id).or_default().push(message);
    }
    groups
        .into_values()
        .filter(|group| !group.is_empty())
        .collect()
}

fn make(channel: &ChannelRef, messages: &[&Message]) -> Option<Window> {
    let (first, last) = (messages.first()?, messages.last()?);
    Some(Window {
        channel: channel.clone(),
        message_ids: messages.iter().map(|m| m.platform_message_id).collect(),
        text: messages
            .iter()
            .map(|m| render(m))
            .collect::<Vec<_>>()
            .join("\n"),
        starts_at: first.created_at,
        ends_at: last.created_at,
        thread_id: first.thread_id,
        window_id: None,
    })
}
