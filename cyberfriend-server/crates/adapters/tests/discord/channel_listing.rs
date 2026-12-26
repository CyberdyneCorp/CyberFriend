//! What `/channels` says, and above all what it does not.
//!
//! Naming a channel tells somebody it exists, so the reply says nothing at all about what the
//! intersection removed: not the names, not the count, not that there were any.
use cyberfriend_adapters::discord::rendering::{NO_CHANNELS_FOR_YOU, channels_message};
use cyberfriend_core::app::channel_listing::ChannelListing;

use crate::support::ch;

const PUBLIC: i64 = 100;
const TEAM: i64 = 200;

fn listing(ids: &[i64]) -> ChannelListing {
    ChannelListing {
        channels: ids.iter().copied().map(ch).collect(),
    }
}

/// Two different wordings would make the reply a test for whether private archives exist.
#[test]
fn the_reply_is_identical_whether_or_not_others_exist() {
    assert_eq!(channels_message(&listing(&[])), NO_CHANNELS_FOR_YOU);
}

#[test]
fn the_reply_lists_readable_channels_as_mentions() {
    let message = channels_message(&listing(&[PUBLIC, TEAM]));
    for part in ["<#100>", "<#200>", "(2)"] {
        assert!(message.contains(part), "{message}");
    }
}

#[test]
fn the_reply_never_names_a_total() {
    for ids in [&[][..], &[PUBLIC]] {
        let message = channels_message(&listing(ids)).to_lowercase();
        for leak in ["cannot read", "can't read", "hidden", "withheld", "more"] {
            assert!(!message.contains(leak), "{leak:?} is in {message}");
        }
    }
}
