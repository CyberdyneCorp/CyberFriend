//! Voice notes and images attached to a captured message.
//!
//! A [`MediaRef`] is what the platform said about an attachment, never its bytes. Capture records
//! a pending row keyed to its message, so everything that removes the message removes the row.
//! Nothing here is verified: type, size and duration are the uploading client's word.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    /// Recorded in the Discord client: the message carries IS_VOICE_MESSAGE.
    Voice,
    /// An uploaded audio file.
    Audio,
    Image,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Voice => "voice",
            Self::Audio => "audio",
            Self::Image => "image",
        }
    }
}

/// Declared audio types captured. Ogg is what a Discord voice note is; the rest are the uploads a
/// transcription endpoint accepts.
pub const AUDIO_TYPES: [&str; 5] = [
    "audio/ogg",
    "audio/mpeg",
    "audio/mp4",
    "audio/wav",
    "audio/webm",
];

/// Declared image types captured. GIF and video are out of scope.
pub const IMAGE_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

/// One attachment, as the platform described it.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaRef {
    pub attachment_id: i64,
    pub kind: MediaKind,
    pub content_type: String,
    pub byte_size: i64,
    /// A signed CDN URL that expires; refreshed each time the message is read again.
    pub url: String,
    pub filename: String,
    /// Set by Discord on voice notes only.
    pub duration_seconds: Option<f64>,
}
