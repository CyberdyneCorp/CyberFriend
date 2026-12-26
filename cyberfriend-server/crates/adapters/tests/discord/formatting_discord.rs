//! What the model is told about Discord's markdown, so the formatter has little to repair.
use cyberfriend_core::app::reasoning::prompts::SYNTHESIS_SYSTEM;

#[test]
fn the_synthesiser_is_asked_for_discord_markdown_without_links() {
    for part in [
        "Discord markdown",
        "\"-# \"",
        "fenced code block",
        "Do not write links",
    ] {
        assert!(SYNTHESIS_SYSTEM.contains(part), "{part}");
    }
}
