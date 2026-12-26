//! Reading back what the stores wrote.
use anyhow::Context;

/// The value a text column stands for. Fails on one this release does not know, which the CHECK
/// constraints should have refused.
pub(crate) fn known<T>(text: &str, parse: impl Fn(&str) -> Option<T>) -> anyhow::Result<T> {
    parse(text).with_context(|| format!("the database holds an unknown value {text:?}"))
}

/// [`known`] for a column that may be NULL.
pub(crate) fn known_or_null<T>(
    text: Option<&str>,
    parse: impl Fn(&str) -> Option<T>,
) -> anyhow::Result<Option<T>> {
    text.map(|text| known(text, parse)).transpose()
}
