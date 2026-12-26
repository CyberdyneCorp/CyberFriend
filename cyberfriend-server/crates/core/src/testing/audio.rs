//! Ogg Opus streams of a chosen length.
//!
//! Only as real as [`ogg_opus`](crate::app::ogg_opus) reads: valid page structure and lacing,
//! `OpusHead` and `OpusTags`, and one TOC byte per audio packet. The payload is silence nobody
//! decodes, and the checksum is left zero.

const OPUS_TAGS: &[u8] = b"OpusTags\0\0\0\0\0\0\0\0";
/// CELT, 20 ms, one frame.
const TWENTY_MS: &[u8] = &[0xf8, 0, 0];
/// CELT, 20 ms frames, six of them: the longest packet there is.
const LONGEST: &[u8] = &[0xfb, 6];

fn opus_head() -> Vec<u8> {
    let mut head = b"OpusHead\x01\x01".to_vec();
    head.extend(312_u16.to_le_bytes());
    head.extend(48_000_u32.to_le_bytes());
    head.extend([0; 3]);
    head
}

/// One page holding whole packets, each shorter than 255 bytes.
fn page(packets: &[&[u8]]) -> Vec<u8> {
    let mut page = b"OggS".to_vec();
    page.extend([0; 10]);
    page.extend(1_u32.to_le_bytes());
    page.extend([0; 8]);
    page.push(packets.len() as u8);
    page.extend(packets.iter().map(|packet| packet.len() as u8));
    page.extend(packets.concat());
    page
}

fn stream(packet: &[u8], count: usize) -> Vec<u8> {
    let mut data = [page(&[&opus_head()]), page(&[OPUS_TAGS])].concat();
    for packets in vec![packet; count].chunks(200) {
        data.extend(page(packets));
    }
    data
}

/// So many seconds of audio, in packets of 20 ms.
pub fn ogg_opus(seconds: usize) -> Vec<u8> {
    stream(TWENTY_MS, seconds * 50)
}

/// The same in the fewest bytes, in packets of 120 ms.
pub fn dense_ogg_opus(seconds: usize) -> Vec<u8> {
    stream(LONGEST, seconds * 25 / 3)
}
