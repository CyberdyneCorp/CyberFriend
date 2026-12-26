//! `#general` typed as text, turned into the link Discord sends when a channel is picked from the
//! list.
//!
//! In a direct message Discord cannot link a channel at all, so "o que eu perdi no #general?" arrives
//! as a word, and catch-up refuses to guess which channel is meant. A name is linked only when exactly
//! one text channel of the server has it. The link grants nothing: whoever uses it still looks the
//! channel up among those the asker may read.
use std::{collections::HashMap, sync::LazyLock};

use cyberfriend_core::{pyregex::Pattern, pytext};

use super::super::cache::Guild;

/// Not `<#123>`, which is a link already, and not `&#39;`.
static CHANNEL_NAME: LazyLock<Pattern> =
    LazyLock::new(|| Pattern::with_lookaround(r"(?<![<\w&])#(?P<name>[\w-]{1,100})"));

pub fn link_channel_names(text: &str, guild: &Guild) -> String {
    if !text.contains('#') {
        return text.to_owned();
    }
    let mut by_name: HashMap<String, Vec<i64>> = HashMap::new();
    for channel in guild.text_channels() {
        let ids = by_name.entry(pytext::casefold(&channel.name)).or_default();
        ids.push(channel.id);
    }
    let mut linked = String::with_capacity(text.len());
    let mut copied = 0;
    for typed in CHANNEL_NAME.captures_all(text) {
        let name = pytext::casefold(typed.name("name").unwrap_or_default());
        if let Some([id]) = by_name.get(&name).map(Vec::as_slice) {
            linked.push_str(&text[copied..typed.start()]);
            linked.push_str(&format!("<#{id}>"));
            copied = typed.end();
        }
    }
    linked.push_str(&text[copied..]);
    linked
}
