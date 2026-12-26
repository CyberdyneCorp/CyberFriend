//! Fixed replies in the reader's language, as `cyberfriend_core::app::wording` has them.
use cyberfriend_core::{app::language::Language, ports::alerts::AlertLanguage};

/// A language the fixed replies are chosen by. Anything but Portuguese reads English.
pub(super) trait Reads: Copy {
    fn portuguese(self) -> bool;
}

impl Reads for Language {
    fn portuguese(self) -> bool {
        self == Self::Portuguese
    }
}

impl Reads for AlertLanguage {
    fn portuguese(self) -> bool {
        self == Self::Portuguese
    }
}

/// `say!(language, "english", "portuguese")`: the sentence in that language, as a `String`. Both
/// may name local variables in braces.
macro_rules! say {
    ($language:expr, $english:literal, $portuguese:literal $(,)?) => {
        if $crate::discord::wording::Reads::portuguese($language) {
            format!($portuguese)
        } else {
            format!($english)
        }
    };
}
pub(super) use say;
