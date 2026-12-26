//! Requests that must not be answered from the corpus because they name something else.
//!
//! - **An explicit web search.** Somebody who says "search the web for" has already said the corpus
//!   is not what they want.
//! - **Operator actions asked for in chat.** Connecting an MCP server widens what the agent can
//!   reach, and indexing a channel makes it permanent. Both have a front door that checks who is
//!   asking; a chat message is not it.
use std::sync::LazyLock;

use crate::{pyregex::Pattern, pytext};

/// Each alternative needs a verb aimed at the web *and* something to look for. "Can you search the
/// web?" asks about the assistant; "search the web for the latest Python release" is the request.
static WEB_REQUEST: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"\b(search|look\s+up|check|browse)\s+(on\s+)?(the\s+)?(web|internet)\s+",
        r"(for|about|on|to\s+find)\s+\S|",
        r"\b(search|look\s+up)\s+\S.{0,80}\s+(online|on\s+the\s+(web|internet))\b|",
        r"\b(search|look\s+up|check)\s+online\s+(for\s+)?\S|",
        r"\bweb\s+search\s+(for|on|about)\s+\S|",
        r"^\s*(please\s+)?google\s+(for\s+)?\S|",
        r"\b(pesquis\w*|procur\w*|busc\w*)\s+(na\s+)?(web|internet)\s+(por|sobre)\s+\S",
    ))
});

/// Whether the person asked, in words, for the web rather than the corpus. Naming the web alone is
/// not a request: "do you have internet access" asks about the assistant.
pub fn explicit_web_search(text: &str) -> bool {
    WEB_REQUEST.is_match(&text.to_lowercase())
}

static MCP_CHANGE: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"\b(add|connect|install|configure|register|enable|set\s+up|setup|attach|",
        r"plug\s+in|hook\s+up|use\s+a\s+new|remove|disconnect|disable|uninstall|",
        r"adicion\w*|conect\w*|instal\w*|configur\w*|remov\w*)\b",
        r".{0,60}\b(mcp|model\s+context\s+protocol)\b",
        r"|\b(mcp|model\s+context\s+protocol)\b.{0,40}\b(server|servidor)\b.{0,40}",
        r"\b(add|connect|install|configure|register|enable|remove|disconnect)\b",
    ))
});

/// Whether chat is asking the assistant to add, change or remove an MCP server.
///
/// Deliberately wider than it needs to be. A false positive tells somebody where the admin console
/// is; a false negative lets a question about wiring new reach into the agent be answered as if
/// chat could do it.
pub fn mcp_change_request(text: &str) -> bool {
    MCP_CHANGE.is_match(&pytext::collapse(&text.to_lowercase()))
}

static INDEX_REQUEST: LazyLock<Pattern> = LazyLock::new(|| {
    Pattern::new(concat!(
        r"^\s*(please\s+)?(/)?(un)?index\b|",
        r"\b(start|stop)\s+(indexing|archiving)\b|",
        r"\b(add|remove)\b.{0,40}\bto\s+(the\s+)?(index|indexing|archive)\b|",
        r"\b(index|unindex|archive)\s+(this\s+channel|#|<#)",
    ))
});

/// Whether chat is asking the assistant to index or unindex a channel.
///
/// Chat cannot do that, whoever is asking: `/index` resolves the requester's Manage Channels
/// permission from the guild. Recognised only so the answer points to the command.
pub fn indexing_request(text: &str) -> bool {
    INDEX_REQUEST.is_match(&text.to_lowercase())
}
