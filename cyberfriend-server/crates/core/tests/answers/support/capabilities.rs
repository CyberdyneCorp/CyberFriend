//! What the assistant says it can do, taken apart.

/// The section of a description under a bold `heading`, or nothing when it is not offered.
pub fn section<'a>(described: &'a str, heading: &str) -> Option<&'a str> {
    let heading = format!("**{heading}**\n");
    let mut sections = described.split("\n\n");
    sections.find_map(|section| section.strip_prefix(heading.as_str()))
}

/// Every message a section offers as an example, without the commands it names.
pub fn examples(described: &str, heading: &str) -> Vec<String> {
    let section = section(described, heading).unwrap_or_default();
    // What is between a pair of backticks is every second piece.
    let quoted = section.split('`').skip(1).step_by(2);
    let typed = quoted.filter(|quoted| !quoted.starts_with('/'));
    typed.map(str::to_owned).collect()
}
