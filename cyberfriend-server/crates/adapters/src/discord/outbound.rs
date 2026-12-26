//! What we send: messages, buttons, embeds and forms.
//!
//! No message of ours may notify anybody, so every body says so itself. There is no way to ask for
//! anything else: `allowed_mentions` is written by [`Body::json`] and is not a field.
use cyberfriend_core::pytext;
use serde_json::{Value, json};

/// Shown to one person only.
const EPHEMERAL: u64 = 1 << 6;

const ACTION_ROW: u8 = 1;
const BUTTON: u8 = 2;
const TEXT_INPUT: u8 = 4;
/// Discord takes five buttons in a row.
const ROW_WIDTH: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
    Primary = 1,
    Secondary = 2,
    Success = 3,
    Danger = 4,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    pub custom_id: String,
    pub label: String,
    pub style: ButtonStyle,
    pub disabled: bool,
}

impl Button {
    /// A button with an id of its own, for a message that is answered by this process.
    pub fn new(label: impl Into<String>, style: ButtonStyle) -> Self {
        Self::persistent(random_id(), label, style)
    }

    /// A button whose id outlives the process, for a message that is answered after a restart too.
    pub fn persistent(
        custom_id: impl Into<String>,
        label: impl Into<String>,
        style: ButtonStyle,
    ) -> Self {
        Self {
            custom_id: custom_id.into(),
            label: label.into(),
            style,
            disabled: false,
        }
    }

    #[must_use]
    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    fn json(&self) -> Value {
        json!({
            "type": BUTTON,
            "style": self.style as u8,
            "disabled": self.disabled,
            "label": self.label,
            "custom_id": self.custom_id,
        })
    }
}

/// Sixteen random bytes as hex, as discord.py names what has no name.
pub fn random_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Embed {
    pub title: String,
    pub description: String,
}

impl Embed {
    /// Its share of the 6000 characters the embeds of one message may hold.
    pub fn size(&self) -> usize {
        pytext::len(&self.title) + pytext::len(&self.description)
    }

    fn json(&self) -> Value {
        json!({"type": "rich", "title": self.title, "description": self.description})
    }
}

/// A message or the change of one. What is `None` is left out, and so left as it is by an edit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Body {
    pub content: Option<String>,
    pub embeds: Option<Vec<Embed>>,
    /// An empty list takes the buttons away.
    pub buttons: Option<Vec<Button>>,
}

impl Body {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: Some(content.into()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_embeds(mut self, embeds: Vec<Embed>) -> Self {
        self.embeds = Some(embeds);
        self
    }

    #[must_use]
    pub fn with_buttons(mut self, buttons: Vec<Button>) -> Self {
        self.buttons = Some(buttons);
        self
    }

    /// The payload, which notifies nobody whatever the text says.
    pub fn json(&self) -> Value {
        let mut payload = json!({
            "tts": false,
            "allowed_mentions": {"parse": [], "replied_user": false},
        });
        if let Some(content) = &self.content {
            payload["content"] = json!(content);
        }
        if let Some(embeds) = &self.embeds {
            payload["embeds"] = embeds.iter().map(Embed::json).collect();
        }
        if let Some(buttons) = &self.buttons {
            payload["components"] = rows(buttons);
        }
        payload
    }

    pub(super) fn json_for(&self, ephemeral: bool) -> Value {
        let mut payload = self.json();
        if ephemeral {
            payload["flags"] = json!(EPHEMERAL);
        }
        payload
    }
}

/// The data of a deferred answer.
pub(super) fn visibility(ephemeral: bool) -> Option<Value> {
    ephemeral.then(|| json!({"flags": EPHEMERAL}))
}

fn rows(buttons: &[Button]) -> Value {
    let row = |buttons: &[Button]| {
        let items: Value = buttons.iter().map(Button::json).collect();
        json!({"type": ACTION_ROW, "components": items})
    };
    buttons.chunks(ROW_WIDTH).map(row).collect()
}

/// A form with one line of text, which is all that is ever asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Form {
    pub custom_id: String,
    pub title: String,
    pub input: TextInput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextInput {
    pub label: String,
    pub placeholder: Option<String>,
    pub max_length: u16,
}

impl Form {
    pub fn new(title: impl Into<String>, input: TextInput) -> Self {
        Self {
            custom_id: random_id(),
            title: title.into(),
            input,
        }
    }

    pub(super) fn json(&self) -> Value {
        let mut input = json!({
            "type": TEXT_INPUT,
            "style": 1,
            "label": self.input.label,
            "custom_id": random_id(),
            "required": true,
            "max_length": self.input.max_length,
        });
        if let Some(placeholder) = &self.input.placeholder {
            input["placeholder"] = json!(placeholder);
        }
        json!({
            "custom_id": self.custom_id,
            "title": self.title,
            "components": [{"type": ACTION_ROW, "components": [input]}],
        })
    }
}
