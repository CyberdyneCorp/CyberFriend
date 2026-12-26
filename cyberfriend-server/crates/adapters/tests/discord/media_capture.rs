//! Which attachments capture records as pending media.
use cyberfriend_adapters::discord::{
    model::{Attachment, ChatMessage},
    source::{media_of, to_message},
};
use cyberfriend_core::domain::media::{MediaKind, MediaRef};

use crate::support::raw;

fn attachment(id: i64, content_type: Option<&str>, filename: &str) -> Attachment {
    Attachment {
        id,
        filename: filename.to_owned(),
        size: 1000,
        url: format!("https://cdn.discordapp.com/attachments/1/2/{filename}?ex=1&is=2&hm=3"),
        content_type: content_type.map(str::to_owned),
        duration: None,
    }
}

fn of_type(content_type: &str) -> Attachment {
    attachment(1, Some(content_type), "file")
}

fn with(attachments: Vec<Attachment>, voice: bool) -> ChatMessage {
    ChatMessage {
        content: String::new(),
        attachments,
        voice,
        ..raw(1)
    }
}

fn kinds(message: &ChatMessage) -> Vec<MediaKind> {
    media_of(message)
        .into_iter()
        .map(|media| media.kind)
        .collect()
}

#[test]
fn a_voice_note_is_told_apart_by_the_message_flag() {
    let note = Attachment {
        size: 48_000,
        duration: Some(6.5),
        ..attachment(10, Some("audio/ogg"), "voice-message.ogg")
    };
    let recorded = MediaRef {
        attachment_id: 10,
        kind: MediaKind::Voice,
        content_type: "audio/ogg".to_owned(),
        byte_size: 48_000,
        url: note.url.clone(),
        filename: "voice-message.ogg".to_owned(),
        duration_seconds: Some(6.5),
    };
    assert_eq!(media_of(&with(vec![note.clone()], true)), [recorded]);
    // The same file uploaded, not recorded, is audio.
    assert_eq!(kinds(&with(vec![note], false)), [MediaKind::Audio]);
}

#[test]
fn allowlisted_audio_uploads_are_audio() {
    for content_type in [
        "audio/mpeg",
        "audio/mp4",
        "audio/wav",
        "audio/webm",
        "AUDIO/OGG; codecs=opus",
    ] {
        let message = with(vec![of_type(content_type)], false);
        assert_eq!(kinds(&message), [MediaKind::Audio], "{content_type}");
    }
}

/// A voice flag on the message does not make an image anything else.
#[test]
fn allowlisted_images_are_images() {
    for content_type in ["image/png", "image/jpeg", "image/webp"] {
        let message = with(vec![of_type(content_type)], true);
        assert_eq!(kinds(&message), [MediaKind::Image], "{content_type}");
    }
}

#[test]
fn anything_else_is_not_recorded() {
    let named = [
        "image/gif",
        "video/mp4",
        "application/pdf",
        "text/plain",
        "audio/flac",
        "",
    ]
    .map(Some);
    for content_type in named.into_iter().chain([None]) {
        let message = with(vec![attachment(1, content_type, "file")], true);
        assert!(media_of(&message).is_empty(), "{content_type:?}");
    }
}

/// The URL is the one thing a later worker would fetch: a host outside the closed set is never kept
/// for it.
#[test]
fn an_attachment_off_the_discord_cdn_is_not_recorded() {
    for url in [
        "https://evil.example/voice.ogg",
        "http://cdn.discordapp.com/attachments/1/2/voice.ogg",
        "https://cdn.discordapp.com.evil.example/voice.ogg",
    ] {
        let elsewhere = Attachment {
            url: url.to_owned(),
            ..of_type("audio/ogg")
        };
        assert!(media_of(&with(vec![elsewhere], true)).is_empty(), "{url}");
    }
}

#[test]
fn each_recordable_attachment_of_a_message_is_kept_in_order() {
    let message = with(
        vec![
            attachment(1, Some("image/png"), "a.png"),
            attachment(2, Some("application/zip"), "b.zip"),
            attachment(3, Some("image/jpeg"), "c.jpg"),
        ],
        false,
    );
    let kept: Vec<_> = media_of(&message)
        .iter()
        .map(|media| media.attachment_id)
        .collect();
    assert_eq!(kept, [1, 3]);
}

#[test]
fn a_message_without_attachments_or_flags_has_no_media() {
    assert!(media_of(&raw(1)).is_empty());
    assert!(to_message(&raw(1)).unwrap().media.is_empty());
}

#[test]
fn the_converted_message_carries_its_media() {
    let message = to_message(&with(vec![of_type("audio/ogg")], true)).unwrap();
    let kinds: Vec<_> = message.media.iter().map(|media| media.kind).collect();
    assert_eq!(kinds, [MediaKind::Voice]);
}
