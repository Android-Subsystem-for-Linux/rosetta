"""Shared Bzlmod SHA-256 validation and async `mctx.facts` digest resolution helpers."""

_HEX_CHARS = "0123456789abcdef"

def validate_sha256(digest, label):
    """Validates and normalizes a 64-hex-character SHA-256 digest."""
    token = digest.lower()
    if len(token) == 64 and all([c in _HEX_CHARS for c in token.elems()]):
        return token
    fail("Invalid SHA-256 digest for {}: '{}'".format(label, digest))

def parse_sha256_text(text, source_url):
    """Parses the first SHA-256 hex digest token from a checksum text file."""
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        token = [p for p in line.replace("\t", " ").split(" ") if p][0]
        return validate_sha256(token, source_url)
    fail("Empty SHA-256 file from {}".format(source_url))

def resolve_url_sha256s(mctx, entries):
    """Resolves SHA-256 digests for `(url, sha256_url)` pairs via `mctx.facts` and async downloads.

    Preserves exact `url` keys in the returned facts dict so `MODULE.bazel.lock` stays stable.
    """
    facts = {}
    pending = {}
    idx = 0
    for url, sha256_url in entries:
        if url in facts:
            continue
        cached = mctx.facts.get(url)
        if cached:
            facts[url] = validate_sha256(cached, url)
            continue
        if url in pending:
            if pending[url][0] != sha256_url:
                fail("Conflicting sha256_url values for {}".format(url))
            continue
        idx += 1
        if sha256_url:
            out = "_sha256_{}.txt".format(idx)
            token = mctx.download(url = sha256_url, output = out, block = False)
            pending[url] = (sha256_url, out, token)
        else:
            out = "_probe_{}".format(idx)
            token = mctx.download(url = url, output = out, block = False)
            pending[url] = ("", out, token)

    for url in sorted(pending.keys()):
        sha256_url, out, token = pending[url]
        res = token.wait()
        if sha256_url:
            digest = parse_sha256_text(mctx.read(out), sha256_url)
        else:
            digest = validate_sha256(res.sha256, url)
        facts[url] = digest
    return facts
