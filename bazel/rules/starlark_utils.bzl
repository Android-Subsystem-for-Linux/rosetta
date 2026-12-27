"""Shared Starlark list and runfiles-path helpers."""

def to_runfiles_path(short_path):
    """Converts a Bazel `File.short_path` to its runfiles-root-relative path."""
    if short_path.startswith("../"):
        return short_path[3:]
    return "_main/" + short_path

def dedupe(items):
    """Returns `items` with duplicates removed while preserving first-seen order."""
    seen = {}
    out = []
    for item in items:
        if item not in seen:
            seen[item] = True
            out.append(item)
    return out

def extract_res_root(path):
    """Returns the `<prefix>/res` root directory for a `.../res/<qualifier>/<file>` path, or None."""
    parts = path.split("/")
    for idx in range(len(parts) - 2, -1, -1):
        if parts[idx] == "res":
            return "/".join(parts[:idx + 1])
    return None
