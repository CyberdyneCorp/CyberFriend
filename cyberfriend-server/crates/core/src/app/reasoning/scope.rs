//! Who a run retrieves as.
//!
//! An answer is bounded by the audience that will receive it, not by the person who asked, so
//! retrieval runs as the asker *intersected with* the audience.
//!
//! There is deliberately no branch on the result being empty: an early exit would make the
//! access-blocked case observably faster, which reintroduces the disclosure one shared wording
//! closes.
use crate::{domain::identity::Viewer, ports::answers::Question};

/// The viewer every retrieval in a run is scoped to, for the whole run.
pub fn retrieval_viewer(question: &Question) -> Viewer {
    let readable = &question.audience.readable_channels;
    Viewer {
        person: question.asker.person.clone(),
        visible_channels: &question.asker.visible_channels & readable,
    }
}
