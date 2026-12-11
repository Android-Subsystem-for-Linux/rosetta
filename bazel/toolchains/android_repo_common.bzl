"""Shared repository-rule helpers for Android SDK and NDK Bzlmod extensions."""

ANDROID_SDK_REPO_XML = "https://dl.google.com/android/repository/repository2-3.xml"
ANDROID_SDK_REPO_BASE = "https://dl.google.com/android/repository/"

def parse_properties(content):
    props = {}
    for raw in content.splitlines():
        line = raw.strip()
        if not line or line.startswith("#") or line.startswith("!"):
            continue
        sep = line.find("=")
        if sep < 0:
            continue
        key = line[:sep].strip()
        val = line[sep + 1:].strip().replace("\\:", ":").replace("\\\\", "\\")
        props[key] = val
    return props

def resolve_sdk_dir(rctx, ws_root):
    env_sdk = rctx.os.environ.get("ANDROID_HOME", "").strip() or rctx.os.environ.get("ANDROID_SDK_ROOT", "").strip()
    if env_sdk:
        p = rctx.path(env_sdk)
        if p.exists:
            return str(p)

    p = ws_root.get_child("local.properties")
    rctx.watch(p)
    if p.exists:
        sdk_dir = parse_properties(rctx.read(p)).get("sdk.dir", "").strip()
        if sdk_dir:
            sdk_path = rctx.path(sdk_dir)
            if sdk_path.exists:
                return str(sdk_path)
    return ""

def try_resolve_ndk_dir(rctx, sdk_dir, ndk_version):
    env_ndk = rctx.os.environ.get("ANDROID_NDK_HOME", "").strip()
    if env_ndk:
        p = rctx.path(env_ndk)
        if p.exists:
            sp = p.get_child("source.properties")
            if sp.exists:
                rev = parse_properties(rctx.read(sp)).get("Pkg.Revision", "")
                if not rev or rev == ndk_version:
                    return str(p)
            else:
                return str(p)

    if sdk_dir:
        cand = rctx.path(sdk_dir).get_child("ndk").get_child(ndk_version)
        if cand.exists:
            return str(cand)
    return ""

def find_host_python_for_extract(rctx, ws_root, ndk_version, purpose):
    py = rctx.which("python3") or rctx.which("python")
    if py:
        return str(py)
    sdk_dir = resolve_sdk_dir(rctx, ws_root)
    local_ndk = try_resolve_ndk_dir(rctx, sdk_dir, ndk_version)
    if local_ndk:
        prebuilt_parent = rctx.path(local_ndk).realpath.get_child("toolchains/llvm/prebuilt")
        if prebuilt_parent.exists:
            rel = "python3/python.exe" if rctx.os.name.startswith("windows") else "python3/bin/python3"
            for e in prebuilt_parent.readdir():
                if e.is_dir:
                    cand = e.get_child(rel)
                    if cand.exists:
                        return str(cand)
    fail("python3 is required to extract {}".format(purpose))

def _extract_xml_tag(block, tag_prefix, end_tag):
    start = block.find(tag_prefix)
    if start < 0:
        return ""
    gt = block.find(">", start)
    if gt < 0:
        return ""
    end = block.find(end_tag, gt + 1)
    if end < 0:
        return ""
    return block[gt + 1:end].strip()

def resolve_sdk_xml_archive(xml_txt, pkg_path, want_host_os = ""):
    needle = 'path="{}"'.format(pkg_path)
    pkg_start = xml_txt.find(needle)
    if pkg_start < 0:
        fail("Android SDK repository2-3.xml missing package {}".format(pkg_path))
    pkg_end = xml_txt.find("</remotePackage>", pkg_start)
    if pkg_end < 0:
        fail("Malformed remotePackage for {} in repository2-3.xml".format(pkg_path))
    pkg_block = xml_txt[pkg_start:pkg_end]
    for chunk in pkg_block.split("<archive>")[1:]:
        arch = chunk.split("</archive>")[0]
        host_os = _extract_xml_tag(arch, "<host-os", "</host-os>")
        if want_host_os and host_os != want_host_os:
            continue
        if not want_host_os and host_os:
            continue
        rel_url = _extract_xml_tag(arch, "<url", "</url>")
        sha1 = _extract_xml_tag(arch, "<checksum", "</checksum>")
        if not rel_url or not sha1:
            fail("Malformed archive for {} in repository2-3.xml".format(pkg_path))
        full_url = rel_url if rel_url.startswith("http") else (ANDROID_SDK_REPO_BASE + rel_url)
        return {"url": full_url, "sha1": sha1.lower()}
    fail("Android SDK repository2-3.xml missing {} archive for {}".format(want_host_os or "any", pkg_path))
