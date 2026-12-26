//! The reply says which half of an answer is the team's own record and which came from elsewhere.
use cyberfriend_adapters::discord::rendering::render_answer;
use cyberfriend_core::{
    app::{
        disclosure::ScopedAnswer,
        reasoning::evidence::{Evidence, SOURCE_WEB},
    },
    domain::{
        identity::{ChannelRef, Channels},
        search::RelevanceSource,
    },
    ports::answers::{Answer, Citation},
};

use crate::support::ch;

fn corpus_item(window_id: i64) -> Citation {
    let text = "we decided to hold the freeze until Tuesday";
    let item = Evidence::new(window_id, ch(100), text, 0.4, RelevanceSource::Reranked);
    let url = format!("https://discord.com/channels/1/100/{window_id}");
    Evidence {
        url,
        author_display: "sam".to_owned(),
        ..item
    }
    .citation()
}

/// Something found outside the corpus.
fn external(id: i64, author: &str, url: &str, source: &str) -> Citation {
    let text = "the vendor's status page reports a rolling outage";
    let item = Evidence::new(
        id,
        ChannelRef::new("web", 0),
        text,
        0.4,
        RelevanceSource::Reranked,
    );
    Evidence {
        url: url.to_owned(),
        author_display: author.to_owned(),
        source_system: source.to_owned(),
        ..item
    }
    .citation()
}

fn web_item(id: i64) -> Citation {
    let url = format!("https://status.example.com/{id}");
    external(id, "status.example.com", &url, SOURCE_WEB)
}

fn render(citations: Vec<Citation>) -> String {
    let answer = Answer::new("Held until Tuesday; the vendor is still degraded.");
    render_answer(&ScopedAnswer {
        answer: Answer {
            citations,
            ..answer
        },
        withheld_from_audience: Channels::new(),
        notice: String::new(),
    })
}

/// The web line is tagged inline as well, so a line read on its own still carries the claim about
/// where it came from.
#[test]
fn an_answer_mixing_both_kinds_renders_them_distinguishably() {
    let rendered = render(vec![corpus_item(1), web_item(2)]);
    let server = rendered.find("**From this server:**").unwrap();
    let web = rendered.find("**From the web:**").unwrap();
    assert!(server < web);
    assert!(rendered.contains("(web) [status.example.com](https://status.example.com/2)"));
    assert!(!rendered.contains("(web) [sam]"));
}

/// The common case is labelled rather than left to inference: a reader should not have to know that
/// the absence of a marker means "ours".
#[test]
fn a_corpus_only_answer_is_labelled_too() {
    let rendered = render(vec![corpus_item(1)]);
    assert!(rendered.contains("**From this server:**"));
    assert!(!rendered.contains("**From the web:**"));
}

#[test]
fn a_plain_port_citation_renders_as_the_corpus() {
    let excerpt = "the espresso machine is broken";
    let rendered = render(vec![Citation::corpus(
        ch(100),
        1,
        "kim",
        excerpt,
        "https://d/1",
    )]);
    assert!(rendered.contains("**From this server:**"));
    assert!(!rendered.contains("(web)"));
}

#[test]
fn a_web_citation_without_a_name_does_not_read_as_a_message() {
    let rendered = render(vec![external(3, "", "https://example.com/3", SOURCE_WEB)]);
    assert!(rendered.contains("open result"));
    assert!(!rendered.contains("jump to message"));
}

/// Five channel hits and one search result must not render as an answer that appears to rest on the
/// channel alone.
#[test]
fn the_citation_cap_never_hides_a_whole_source() {
    let mut citations: Vec<_> = (1..7).map(corpus_item).collect();
    citations.push(web_item(99));
    let rendered = render(citations);
    assert!(rendered.contains("**From the web:**"));
    assert!(rendered.matches("\n1. ").count() + rendered.matches("\n2. ").count() <= 2);
    // Numbering is continuous across the groups, so the cap is still five.
    assert!(rendered.contains("5. ") && !rendered.contains("6. "));
}

#[test]
fn an_unknown_source_is_named_rather_than_assumed_to_be_ours() {
    let url = "https://tickets.example.com/OPS-12";
    let rendered = render(vec![external(4, "tickets", url, "ticketing")]);
    assert!(rendered.contains("**From ticketing:**"));
    assert!(rendered.contains("(ticketing) [tickets]"));
}
