//! The quoted line above the answer to a voice message, and where voice is offered.
use cyberfriend_adapters::discord::rendering::heard_line;
use cyberfriend_core::{
    app::{
        language::Language::{English, Portuguese},
        self_description::Capabilities,
        voice::{HEARD_CHARS, heard_excerpt},
    },
    pytext,
};

#[test]
fn the_heard_line_is_small_quoted_escaped_and_clipped() {
    let words = "palavra ".repeat(60);
    let line = heard_line(&format!("@everyone **olha** {words}"));
    assert!(
        line.starts_with("-# \u{1f3a4} \"") && line.ends_with("…\""),
        "{line}"
    );
    assert!(!line.contains('\n'));
    assert!(line.contains(r"\*\*olha\*\*"));
    assert!(!line.contains("@everyone"));
    assert!(pytext::len(&heard_excerpt(&words)) <= HEARD_CHARS);
}

#[test]
fn the_description_offers_voice_only_where_it_is_on() {
    for (language, phrase) in [(English, "voice message"), (Portuguese, "áudio")] {
        let described = |voice_questions| {
            let capabilities = Capabilities {
                voice_questions,
                ..Capabilities::default()
            };
            capabilities.describe(language, false)
        };
        assert!(described(true).contains(phrase), "{phrase}");
        assert!(!described(false).contains(phrase), "{phrase}");
    }
}
