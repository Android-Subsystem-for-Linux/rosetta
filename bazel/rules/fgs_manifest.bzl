"""Generic project-agnostic Android foregroundServiceType manifest aggregation rules."""

load("@rules_android//android:rules.bzl", "android_library")

VALID_FGS_TYPES = (
    "camera",
    "connectedDevice",
    "dataSync",
    "health",
    "location",
    "mediaPlayback",
    "mediaProcessing",
    "mediaProjection",
    "microphone",
    "phoneCall",
    "remoteMessaging",
    "shortService",
    "specialUse",
    "systemExempted",
)

FGS_TAG_PREFIX = "fgs_type:"

FgsManifestInfo = provider(
    doc = "Aggregated foregroundServiceType metadata for a target Android service.",
    fields = {
        "service": "Fully-qualified Android service class name.",
        "types": "Ordered deduplicated list of Android foregroundServiceType attribute tokens.",
    },
)

_CollectedFgsTagsInfo = provider(
    doc = "Transitively collected foregroundServiceType contribution tags.",
    fields = {
        "tags": "depset of 'fgs_type:<service>:<type>' strings.",
    },
)

def encode_service_fgs_tags(service_fgs_types):
    """Validates a service -> [fgs_type] dict and returns Bazel tag strings."""
    tags = []
    for service, fgs_types in service_fgs_types.items():
        if not service or ":" in service:
            fail("Invalid service class name in service_fgs_types: %r" % service)
        for fgs_type in fgs_types:
            if fgs_type not in VALID_FGS_TYPES:
                fail(
                    "Unsupported Android foregroundServiceType %r for %s (valid: %s)" % (
                        fgs_type,
                        service,
                        ", ".join(VALID_FGS_TYPES),
                    ),
                )
            tags.append("%s%s:%s" % (FGS_TAG_PREFIX, service, fgs_type))
    return tags

def _collect_fgs_tags_aspect_impl(_target, ctx):
    direct = []
    if hasattr(ctx.rule.attr, "tags"):
        for tag in ctx.rule.attr.tags:
            if tag.startswith(FGS_TAG_PREFIX):
                direct.append(tag)
    transitive = []
    for attr_name in ("deps", "exports", "runtime_deps"):
        if hasattr(ctx.rule.attr, attr_name):
            val = getattr(ctx.rule.attr, attr_name)
            if type(val) == "list":
                for dep in val:
                    if _CollectedFgsTagsInfo in dep:
                        transitive.append(dep[_CollectedFgsTagsInfo].tags)
    return [_CollectedFgsTagsInfo(tags = depset(direct, transitive = transitive))]

_collect_fgs_tags_aspect = aspect(
    implementation = _collect_fgs_tags_aspect_impl,
    attr_aspects = ["deps", "exports", "runtime_deps"],
)

def _generate_fgs_manifest_impl(ctx):
    service = ctx.attr.service
    expected_prefix = "%s%s:" % (FGS_TAG_PREFIX, service)

    seen = {}
    ordered = []
    for base in ctx.attr.base_types:
        if base not in VALID_FGS_TYPES:
            fail("Unsupported Android foregroundServiceType %r in base_types" % base)
        if base not in seen:
            seen[base] = True
            ordered.append(base)

    extra = {}
    for dep in ctx.attr.deps:
        if _CollectedFgsTagsInfo not in dep:
            continue
        for tag in dep[_CollectedFgsTagsInfo].tags.to_list():
            if not tag.startswith(expected_prefix):
                continue
            fgs_type = tag[len(expected_prefix):]
            if fgs_type not in VALID_FGS_TYPES:
                fail("Unsupported Android foregroundServiceType %r in tag %r" % (fgs_type, tag))
            if fgs_type not in seen:
                extra[fgs_type] = True

    for fgs_type in sorted(extra.keys()):
        ordered.append(fgs_type)

    if not ordered:
        fail("merged_fgs_manifest requires at least one foregroundServiceType for %s" % service)

    fgs_attr = "|".join(ordered)
    out = ctx.actions.declare_file(ctx.attr.name + ".xml")
    xml = """<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    xmlns:tools="http://schemas.android.com/tools">
    <application>
        <service
            android:name="%s"
            android:foregroundServiceType="%s"
            tools:replace="android:foregroundServiceType" />
    </application>
</manifest>
""" % (service, fgs_attr)
    ctx.actions.write(output = out, content = xml)
    return [
        DefaultInfo(files = depset([out])),
        FgsManifestInfo(service = service, types = ordered),
    ]

_generate_fgs_manifest = rule(
    implementation = _generate_fgs_manifest_impl,
    attrs = {
        "service": attr.string(mandatory = True),
        "base_types": attr.string_list(default = []),
        "deps": attr.label_list(aspects = [_collect_fgs_tags_aspect]),
    },
)

def merged_fgs_manifest(
        name,
        service,
        custom_package,
        deps,
        base_types = [],
        visibility = None):
    """Aggregates foregroundServiceType contributions from deps into a manifest-exporting library.

    Creates:
      - `<name>`: android_library exporting the merged `<service tools:replace="..."/>` manifest.
      - `<name>_info`: FgsManifestInfo target consumable by apk_audit_test.
    """
    info_name = name + "_info"
    _generate_fgs_manifest(
        name = info_name,
        service = service,
        base_types = base_types,
        deps = deps,
        visibility = visibility,
    )
    android_library(
        name = name,
        custom_package = custom_package,
        exports_manifest = 1,
        manifest = ":" + info_name,
        visibility = visibility,
    )
