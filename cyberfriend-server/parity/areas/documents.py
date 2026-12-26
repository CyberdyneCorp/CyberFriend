import hashlib

from chatmemory.app.documents import chunking, fencing, links, model, policy, sniffing
from chatmemory.domain.identity import ChannelRef, PersonRef
from chatmemory.domain.messages import Message

CHUNKER = chunking.ProseChunker(policy.ChunkingLimits(max_tokens=40, overlap_tokens=12))
LIMITS = policy.ParsingLimits()
# Whole top-level domains, so that most links in the corpus have a configured source.
HOSTS = frozenset({"com", "test", "so", "org", "net", "io", "example", "app", "dev", "localhost"})
POLICY = policy.DocumentPolicy(
    external=policy.ExternalPolicy(
        enabled=True, sources=(policy.ExternalSource(name="any", hosts=HOSTS),)
    )
)


def digest(parts):
    """The answers would make a file of many megabytes; their hash says as much."""
    return hashlib.sha256("\x1f".join(parts).encode()).hexdigest()[:16]


def segments(text):
    return chunking.detect_headings(text.splitlines(), "p. 1")


def headings(text):
    return [[s.text, s.location, s.heading_level] for s in segments(text) if s.is_heading]


def chunks(text):
    found = CHUNKER.chunk(segments(text))
    parts = [p for c in found for p in (str(c.ordinal), c.text, c.location, str(c.heading))]
    return [len(found), digest(parts)] if found else []


def followed_links(text):
    message = Message(1, ChannelRef("discord", 1), PersonRef("discord", 1), text, None)
    try:
        return [link.url for link in links.links_from_message(message, POLICY)]
    except ValueError:  # urlsplit refuses the URL; Rust does not follow it
        return []


def sniffed(data):
    result = sniffing.sniff(data, LIMITS)
    if result.fmt is model.DocumentFormat.PLAIN_TEXT:
        return None
    return (result.fmt or result.skipped).value


def declared(name, media_type):
    found = sniffing.declared_format(name, media_type)
    return found and found.value


FUNCTIONS = {
    "chunks": chunks,
    "chunks_of_many_lines": lambda text: chunks("\n".join([text] * 12)),
    "chunks_of_one_line": lambda text: chunks(" ".join([text] * 12)),
    "declared_by_name": lambda text: declared(text, None),
    "declared_by_type": lambda text: declared("notes", text),
    "headings": headings,
    "links": followed_links,
    "neutralised": lambda text: None if (n := fencing.neutralise(text)) == text else n,
    "sniffed": lambda text: sniffed(text.encode()),
    "sniffed_utf16": lambda text: sniffed(text.encode("utf-16")),
}
