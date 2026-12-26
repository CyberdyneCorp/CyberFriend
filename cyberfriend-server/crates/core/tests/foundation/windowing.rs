//! Windowing: the choice that most determines whether retrieval works.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::windowing::{WindowBuilder, approximate_tokens},
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::{Message, Window},
    },
};

fn t0() -> DateTime<Utc> {
    "2026-09-13T12:00:00Z".parse().unwrap()
}

fn said(id: i64, minutes: i64, content: &str) -> Message {
    let at = t0() + TimeDelta::minutes(minutes);
    Message::new(
        id,
        ChannelRef::new("discord", 1),
        PersonRef::new("discord", 10),
        content,
        at,
    )
}

fn msg(id: i64, minutes: i64) -> Message {
    said(id, minutes, "hello")
}

fn threaded(id: i64, minutes: i64, thread: i64) -> Message {
    Message {
        thread_id: Some(thread),
        ..msg(id, minutes)
    }
}

fn deleted(id: i64, minutes: i64) -> Message {
    Message {
        deleted_at: Some(t0()),
        ..msg(id, minutes)
    }
}

fn build(builder: WindowBuilder, messages: &[Message]) -> Vec<Window> {
    builder.build(&ChannelRef::new("discord", 1), messages)
}

fn ids(windows: &[Window]) -> Vec<Vec<i64>> {
    windows.iter().map(|w| w.message_ids.clone()).collect()
}

#[test]
fn consecutive_messages_form_one_window() {
    let windows = build(WindowBuilder::default(), &[msg(1, 0), msg(2, 1), msg(3, 2)]);
    assert_eq!(ids(&windows), [[1, 2, 3]]);
}

/// A conversation resuming hours later is not the same conversation.
#[test]
fn long_silence_splits_a_window() {
    let builder = WindowBuilder {
        gap: TimeDelta::minutes(15),
        ..Default::default()
    };
    let windows = build(builder, &[msg(1, 0), msg(2, 1), msg(3, 120)]);
    assert_eq!(ids(&windows), [vec![1, 2], vec![3]]);
}

#[test]
fn message_count_caps_a_window() {
    let builder = WindowBuilder {
        max_messages: 3,
        ..Default::default()
    };
    let messages: Vec<_> = (1..8).map(|i| msg(i, 0)).collect();
    assert_eq!(
        ids(&build(builder, &messages)),
        [vec![1, 2, 3], vec![4, 5, 6], vec![7]]
    );
}

/// Sizing is in tokens, so one long message can close a window early.
#[test]
fn token_budget_caps_a_window() {
    let builder = WindowBuilder {
        max_messages: 100,
        max_tokens: 40,
        ..Default::default()
    };
    let long = |id, letter: &str| said(id, id, &letter.repeat(90));
    assert!(build(builder, &[long(1, "x"), long(2, "y"), long(3, "z")]).len() > 1);
}

/// A thread is already a conversation; interleaving it loses that.
#[test]
fn threads_are_grouped_separately() {
    let messages = [
        msg(1, 0),
        threaded(2, 1, 500),
        msg(3, 2),
        threaded(4, 3, 500),
    ];
    let windows = build(WindowBuilder::default(), &messages);
    let grouped: Vec<_> = windows
        .iter()
        .map(|w| (w.thread_id, w.message_ids.clone()))
        .collect();
    assert_eq!(grouped, [(None, vec![1, 3]), (Some(500), vec![2, 4])]);
}

#[test]
fn deleted_messages_never_enter_a_window() {
    let windows = build(
        WindowBuilder::default(),
        &[msg(1, 0), deleted(2, 1), msg(3, 2)],
    );
    assert_eq!(ids(&windows), [[1, 3]]);
    assert_eq!(windows[0].text, "10: hello\n10: hello");
}

#[test]
fn window_carries_its_time_span() {
    let windows = build(WindowBuilder::default(), &[msg(1, 0), msg(2, 5)]);
    assert_eq!(windows[0].starts_at, t0());
    assert_eq!(windows[0].ends_at, t0() + TimeDelta::minutes(5));
}

#[test]
fn empty_input_yields_no_windows() {
    assert!(build(WindowBuilder::default(), &[]).is_empty());
}

#[test]
fn all_deleted_yields_no_windows() {
    assert!(build(WindowBuilder::default(), &[deleted(1, 0)]).is_empty());
}

#[test]
fn windows_are_ordered_oldest_first() {
    let builder = WindowBuilder {
        max_messages: 1,
        ..Default::default()
    };
    let windows = build(builder, &[msg(3, 60), msg(1, 0), msg(2, 30)]);
    assert_eq!(ids(&windows), [[1], [2], [3]]);
}

/// Over-counting splits early; under-counting truncates at the model.
#[test]
fn token_approximation_is_conservative() {
    assert!(approximate_tokens("hello world") >= 1);
    assert_eq!(approximate_tokens(""), 1);
}
