//! How long an Ogg Opus recording really is, counted from its packets.
//!
//! A voice message's declared duration is written by the client that uploaded it, so it bounds
//! nothing, and an Ogg page's granule position is as much the sender's claim. What a decoder plays
//! is the sum of the frames in every Opus packet, and each packet states its own frame size and
//! count in its first bytes (RFC 6716, section 3.1). So the length is counted here.
//!
//! The parse is strict, and anything it does not recognise is refused: bytes outside a page, a
//! second logical stream, a first packet that is not `OpusHead`. Where a packet is ambiguous it is
//! counted as long as an Opus packet can be, so the count can only err towards more.

/// Opus timestamps are always in 48 kHz samples, whatever the input rate.
pub const SAMPLE_RATE: u32 = 48_000;

const PAGE_HEADER: usize = 27;
/// How much of each packet is kept: only the headers and the first bytes are read, and a 10 MB
/// packet must not cost 10 MB to join.
const KEPT: usize = 16;

const SILK_FRAMES: [u64; 4] = [480, 960, 1920, 2880];
const HYBRID_FRAMES: [u64; 2] = [480, 960];
const CELT_FRAMES: [u64; 4] = [120, 240, 480, 960];
/// 120 ms, the most one Opus packet can hold.
const LONGEST_PACKET: u64 = 5760;

struct Page<'a> {
    serial: &'a [u8],
    /// The size of each segment; one of 255 continues the packet.
    lacing: &'a [u8],
    body: &'a [u8],
    /// What follows the page.
    rest: &'a [u8],
}

/// The page `data` starts with, or `None` when it does not start with a whole one.
fn page(data: &[u8]) -> Option<Page<'_>> {
    let (header, rest) = data.split_at_checked(PAGE_HEADER)?;
    if !header.starts_with(b"OggS") {
        return None;
    }
    let (lacing, rest) = rest.split_at_checked(header[PAGE_HEADER - 1].into())?;
    let size = lacing.iter().copied().map(usize::from).sum();
    let (body, rest) = rest.split_at_checked(size)?;
    Some(Page {
        serial: &header[14..18],
        lacing,
        body,
        rest,
    })
}

/// The first bytes of every packet, in order, across page boundaries. `None` for anything but a
/// single, whole Ogg stream.
fn packet_heads(data: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut heads = Vec::new();
    let mut pending = Vec::new();
    let mut open_packet = false;
    let mut stream = None;
    let mut left = data;
    while !left.is_empty() {
        let page = page(left)?;
        if *stream.get_or_insert(page.serial) != page.serial {
            return None;
        }
        left = page.rest;
        let mut body = page.body;
        for size in page.lacing {
            let (segment, after) = body.split_at((*size).into());
            body = after;
            pending.extend(segment.iter().take(KEPT - pending.len()));
            open_packet = *size == 255;
            if !open_packet {
                heads.push(std::mem::take(&mut pending));
            }
        }
    }
    if open_packet {
        // A packet the stream never finished still reaches the decoder.
        heads.push(pending);
    }
    Some(heads)
}

/// What one packet decodes to, from its first bytes.
fn samples(head: &[u8]) -> u64 {
    let Some(first) = head.first() else {
        return LONGEST_PACKET;
    };
    let config = usize::from(first >> 3);
    let frame = match config {
        0..12 => SILK_FRAMES[config % 4],
        12..16 => HYBRID_FRAMES[config % 2],
        _ => CELT_FRAMES[config % 4],
    };
    match first & 3 {
        0 => frame,
        1 | 2 => 2 * frame,
        _ => head
            .get(1)
            .map_or(LONGEST_PACKET, |count| u64::from(count & 0x3f) * frame),
    }
}

/// The seconds of audio in an Ogg Opus stream, or `None` if it is not one.
pub fn opus_seconds(data: &[u8]) -> Option<f64> {
    let heads = packet_heads(data)?;
    let [head, tags, audio @ ..] = heads.as_slice() else {
        return None;
    };
    if !head.starts_with(b"OpusHead") || !tags.starts_with(b"OpusTags") {
        return None;
    }
    let total: u64 = audio.iter().map(|head| samples(head)).sum();
    Some(total as f64 / f64::from(SAMPLE_RATE))
}
