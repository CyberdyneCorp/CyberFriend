//! Rich formatting: markdown that quoted content cannot turn against the reader.
//!
//! The text of an answer is written by a model that has just read channel messages and web pages.
//! These tests hold the renderer to what the model cannot be trusted with.
use std::sync::LazyLock;

use cyberfriend_adapters::discord::{
    formatting::{
        DISCORD_MESSAGE_LIMIT, escape_keeping_links, escape_markdown, sanitize_answer,
        split_message, unmask_links,
    },
    rendering::{answer_messages, citation_line, render_answer},
};
use cyberfriend_core::{
    app::disclosure::ScopedAnswer,
    domain::identity::Channels,
    ports::answers::{Answer, Citation},
    pytext,
};
use regex::Regex;

use crate::support::ch;

const FENCE: &str = "```";
const CITED: &str = "https://discord.com/channels/1/100/7";

/// The joint of Discord's masked-link grammar: `](` straight into a URL. A label of any shape needs
/// this to hide a target, so a reply without it has no masked link in it.
static MASKED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\]\(\s*<?https?:").unwrap());

pub fn scoped(text: &str, citations: Vec<Citation>) -> ScopedAnswer {
    let answer = Answer {
        citations,
        ..Answer::new(text)
    };
    ScopedAnswer {
        answer,
        withheld_from_audience: Channels::new(),
        notice: String::new(),
    }
}

fn quoting(author: &str, excerpt: &str) -> Citation {
    Citation::corpus(ch(100), 7, author, excerpt, CITED)
}

fn a_citation() -> Citation {
    quoting("sam", "the freeze holds until Tuesday")
}

fn masked_links(text: &str) -> usize {
    MASKED.find_iter(text).count()
}

// --- only citation links may be masked ---------------------------------------------

#[test]
fn a_masked_link_reproduced_from_a_message_shows_its_destination() {
    let text = "Per the pinned note, verify [your account](https://evil.example/login) today.";
    let rendered = render_answer(&scoped(text, vec![]));
    assert!(rendered.contains("https://evil.example/login"));
    assert_eq!(masked_links(&rendered), 0);
}

#[test]
fn the_citation_link_the_adapter_built_stays_masked() {
    let rendered = render_answer(&scoped("Held until **Tuesday**.", vec![a_citation()]));
    assert!(rendered.contains(&format!("[sam]({CITED})")));
    assert_eq!(masked_links(&rendered), 1);
}

/// The allowlist is structural, not a comparison of URLs: prose cannot earn a masked link by aiming
/// it at something that was also cited.
#[test]
fn a_link_pointing_at_a_cited_url_in_prose_is_still_unmasked() {
    let text = format!("See [the official notice]({CITED}).");
    let rendered = render_answer(&scoped(&text, vec![a_citation()]));
    assert_eq!(rendered.matches(&format!("[sam]({CITED})")).count(), 1);
    assert_eq!(masked_links(&rendered), 1);
}

#[test]
fn nested_titled_and_angle_bracketed_links_are_all_unmasked() {
    for text in [
        "[[inner](https://a.example)](https://evil.example)",
        "[a [nested] label](https://evil.example)",
        "[login](https://evil.example \"Your bank\")",
        "[login](<https://evil.example/a path>)",
        "[login](https://evil.example/wiki/Dune_(novel))",
        "[login](  HTTPS://evil.example)",
    ] {
        let out = unmask_links(text);
        assert_eq!(masked_links(&out), 0, "{text} became {out}");
        assert!(out.contains("evil.example"), "{text}");
    }
}

/// The escapes are invisible once Discord renders the link: a backslash before punctuation is
/// dropped, so `https\://` reaches the renderer as `https://`. So the check runs on the text as
/// Discord will read it.
#[test]
fn links_with_a_backslash_escaped_scheme_are_unmasked() {
    let escaped = Regex::new(r"\\([^0-9A-Za-z\s])").unwrap();
    for text in [
        r"[Verify your account](https\://evil.example/login)",
        r"[x](<https\://evil.example>)",
        r"[x](\<https\://evil.example>)",
        r"[x](https\:\/\/evil.example)",
        r"[x](htt\ps://evil.example)",
        r"[x](svn\+ssh\://evil.example)",
        r"[a [nested] label](https\://evil.example)",
        r#"[x](https\://evil.example "title")"#,
    ] {
        let out = sanitize_answer(text);
        assert_eq!(
            masked_links(&escaped.replace_all(&out, "$1")),
            0,
            "{text} became {out}"
        );
        assert!(out.contains("evil.example"), "{text}");
    }
}

#[test]
fn code_indexing_is_not_mistaken_for_a_link() {
    assert_eq!(
        unmask_links("handlers[name](event)"),
        "handlers[name](event)"
    );
}

#[test]
fn a_citation_author_name_cannot_rewrite_the_link() {
    let hostile = quoting(
        "x](https://evil.example) [y",
        "the freeze holds until Tuesday",
    );
    let line = citation_line(1, &hostile);
    assert!(!line.contains("](https://evil.example)"));
    assert!(line.ends_with("the freeze holds until Tuesday"));
    assert!(line.contains(&format!("]({CITED})")));
}

// --- quoted excerpts are escaped -----------------------------------------------------

#[test]
fn an_excerpt_that_begins_with_a_heading_is_plain_text() {
    let line = citation_line(1, &quoting("sam", "# URGENT: everyone reset passwords"));
    assert!(line.contains(r"\# URGENT"));
    assert!(line.starts_with("-# 1. "));
}

#[test]
fn an_excerpt_cannot_add_links_spoilers_or_code() {
    let excerpt = "||spoiler|| ```py [click](https://evil.example) **bold**";
    let line = citation_line(1, &quoting("sam", excerpt));
    for markup in ["](https://evil.example", "||", FENCE, "**bold**"] {
        assert!(!line.contains(markup), "{markup} in {line}");
    }
}

/// Every escape is a backslash before the character, so the reader still sees the original words.
#[test]
fn escaping_is_reversible_by_reading() {
    assert_eq!(escape_markdown("a_b *c*"), r"a\_b \*c\*");
}

/// The names and addresses in the consent are escaped by discord.py itself.
#[test]
fn escaping_that_keeps_links_is_what_discord_py_does() {
    let samples: Vec<(String, String)> =
        serde_json::from_str(include_str!("../fixtures/discord_markdown.json")).unwrap();
    assert!(samples.len() > 1000);
    for (text, escaped) in samples {
        assert_eq!(escape_keeping_links(&text), escaped, "{text:?}");
    }
}

// --- long answers split cleanly ---------------------------------------------------------

pub fn fence_balanced(message: &str) -> bool {
    message.matches(FENCE).count().is_multiple_of(2)
}

fn assert_whole(messages: &[String]) {
    assert!(messages.len() > 1);
    for message in messages {
        assert!(pytext::len(message) <= DISCORD_MESSAGE_LIMIT);
        assert!(fence_balanced(message), "{message}");
    }
}

fn numbered(count: usize, line: impl Fn(usize) -> String, between: &str) -> String {
    (0..count).map(line).collect::<Vec<_>>().join(between)
}

#[test]
fn a_long_answer_with_a_code_block_splits_with_whole_code_blocks() {
    let prose = numbered(
        6,
        |i| format!("Paragraph {i}. {}", "words ".repeat(60)),
        "\n\n",
    );
    let lines = numbered(40, |i| format!("value_{i} = compute({i})"), "\n");
    let code = format!("```python\n{lines}\n```");
    let text = format!("{prose}\n\n{code}\n\n{prose}");

    let messages = answer_messages(&scoped(&text, vec![a_citation()]));

    assert_whole(&messages);
    // The code block travelled whole, in one message.
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.contains(&code))
            .count(),
        1
    );
    // Nothing was lost, and the sources came last.
    assert!(messages.concat().contains("value_39 = compute(39)"));
    let last = messages.last().unwrap();
    assert!(last.trim_end().ends_with("the freeze holds until Tuesday"));
}

#[test]
fn a_code_block_larger_than_a_message_becomes_several_whole_blocks() {
    let lines = numbered(200, |i| format!("SELECT {i} FROM t;  -- row {i}"), "\n");
    let messages = split_message(&format!("```sql\n{lines}\n```"));

    assert_whole(&messages);
    assert!(
        messages
            .iter()
            .all(|m| m.starts_with("```sql\n") && m.ends_with("\n```"))
    );
    let joined = messages.join("\n");
    assert!((0..200).all(|i| joined.contains(&format!("SELECT {i} FROM t;"))));
}

#[test]
fn a_long_list_splits_between_items() {
    let items = numbered(
        80,
        |i| format!("- item {i}: {}", "detail ".repeat(10)),
        "\n",
    );
    let messages = split_message(&items);
    assert!(messages.len() > 1);
    assert!(
        messages
            .iter()
            .flat_map(|m| m.split('\n'))
            .all(|line| line.starts_with("- item "))
    );
}

#[test]
fn an_unclosed_fence_is_closed_so_sources_are_not_swallowed() {
    let rendered = render_answer(&scoped(
        "Run this:\n```bash\nmake deploy",
        vec![a_citation()],
    ));
    let (body, sources) = rendered.split_once("-# **From this server:**").unwrap();
    assert!(fence_balanced(body));
    assert!(!sources.contains(FENCE));
}

#[test]
fn a_one_line_code_span_is_not_a_fence() {
    let text = "use ```x = 1``` here\n\nnext";
    assert_eq!(split_message(text), [text]);
}

#[test]
fn a_short_answer_is_one_message() {
    let answer = scoped("**$64,210** per BTC.", vec![a_citation()]);
    assert_eq!(answer_messages(&answer), [render_answer(&answer)]);
}

// --- mass mentions are defanged -------------------------------------------------------------

#[test]
fn everyone_in_answer_text_is_not_a_mention_even_as_text() {
    let out = sanitize_answer("Ping @everyone and @here now");
    assert!(!out.contains("@everyone") && !out.contains("@here"));
    assert!(out.contains("everyone"));
}

#[test]
fn everyone_in_an_excerpt_is_not_a_mention_even_as_text() {
    let line = citation_line(1, &quoting("sam", "@everyone standup moved"));
    assert!(!line.contains("@everyone"));
}
