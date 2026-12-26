//! Counting an Ogg Opus stream's real length, which the voice caps rest on.
//!
//! The declared duration is the sender's word; this count is the bot's. So each test is a way the
//! count could be made to come out short, and checks it errs long or refuses instead.
use cyberfriend_core::app::ogg_opus::opus_seconds;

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

/// One Ogg page with exactly the segment table given. The checksum is left zero.
fn raw_page(lacing: &[u8], body: &[u8], serial: u32) -> Vec<u8> {
    let mut page = b"OggS".to_vec();
    page.extend([0; 10]);
    page.extend(serial.to_le_bytes());
    page.extend([0; 8]);
    page.push(lacing.len().try_into().unwrap());
    page.extend(lacing);
    page.extend(body);
    page
}

/// One Ogg page holding whole `packets`.
fn page_of(packets: &[&[u8]], serial: u32) -> Vec<u8> {
    let mut lacing = Vec::new();
    for packet in packets {
        lacing.extend(vec![255; packet.len() / 255]);
        lacing.push((packet.len() % 255) as u8);
    }
    raw_page(&lacing, &packets.concat(), serial)
}

fn page(packets: &[&[u8]]) -> Vec<u8> {
    page_of(packets, 1)
}

/// A stream of `count` equal audio packets.
fn stream(packet: &[u8], count: usize) -> Vec<u8> {
    let mut data = [page(&[&opus_head()]), page(&[OPUS_TAGS])].concat();
    for packets in vec![packet; count].chunks(200) {
        data.extend(page(packets));
    }
    data
}

fn assert_seconds(data: &[u8], expected: f64) {
    let seconds = opus_seconds(data).unwrap();
    assert!((seconds - expected).abs() < 1e-6, "{seconds} != {expected}");
}

#[test]
fn a_stream_is_as_long_as_its_packets() {
    assert_seconds(&stream(TWENTY_MS, 360), 7.2);
    assert_seconds(&stream(LONGEST, 5000), 600.0);
}

#[test]
fn each_packet_counts_what_its_toc_byte_says() {
    let cases: [(&str, &[u8], f64); 10] = [
        ("SILK 10 ms", &[0x00], 480.0),
        ("SILK 60 ms", &[0x18], 2880.0),
        ("hybrid 10 ms", &[0x60], 480.0),
        ("hybrid 20 ms", &[0x78], 960.0),
        ("CELT 2.5 ms", &[0x80], 120.0),
        ("CELT 20 ms, two frames", &[0xf9], 1920.0),
        ("CELT 20 ms, two frames of different sizes", &[0xfa], 1920.0),
        (
            "CELT 20 ms, code 3 with three frames",
            &[0xfb, 0x03],
            2880.0,
        ),
        (
            "code 3 missing its count: the longest packet",
            &[0xfb],
            5760.0,
        ),
        ("an empty packet is concealed: the longest too", &[], 5760.0),
    ];
    for (name, packet, samples) in cases {
        let seconds = opus_seconds(&stream(packet, 1));
        assert_eq!(seconds, Some(samples / 48_000.0), "{name}");
    }
}

#[test]
fn a_packet_spanning_pages_is_counted_once() {
    let mut big = vec![0; 601];
    big[0] = 0xf8;
    let data = [
        stream(TWENTY_MS, 0),
        // 601 bytes: 255 + 255 on one page, the last 91 on the next.
        raw_page(&[255, 255], &big[..510], 1),
        raw_page(&[91], &big[510..], 1),
    ]
    .concat();
    assert_seconds(&data, 0.02);
}

#[test]
fn a_packet_the_stream_never_finishes_is_still_counted() {
    let mut unfinished = vec![0; 255];
    unfinished[0] = 0xf8;
    let data = [stream(TWENTY_MS, 0), raw_page(&[255], &unfinished, 1)].concat();
    assert_seconds(&data, 0.02);
}

#[test]
fn anything_but_one_whole_opus_stream_is_refused() {
    let three_seconds = stream(TWENTY_MS, 150);
    let trailing = b"trailing bytes a decoder might resync into";
    let not_opus = [
        page(&[b"OpusHeaX\0\0\0\0\0\0\0\0\0\0\0"]),
        page(&[OPUS_TAGS]),
        page(&[&[0xf8]]),
    ];
    let cases = [
        ("empty", Vec::new()),
        ("not ogg", b"%PDF-1.7".to_vec()),
        ("ogg magic only", [&b"OggS\x00\x02"[..], &[0; 64]].concat()),
        ("trailing bytes", [&three_seconds[..], trailing].concat()),
        ("leading bytes", [b"junk", &three_seconds[..]].concat()),
        ("not opus", not_opus.concat()),
        (
            "no tags",
            [page(&[&opus_head()]), page(&[b"Vorbis"])].concat(),
        ),
        (
            "second stream",
            [stream(TWENTY_MS, 0), page_of(&[&[0xf8]], 2)].concat(),
        ),
        (
            "truncated page",
            three_seconds[..three_seconds.len() - 1].to_vec(),
        ),
    ];
    for (name, data) in cases {
        assert_eq!(opus_seconds(&data), None, "{name}");
    }
}
