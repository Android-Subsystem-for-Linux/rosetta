"""Extracts FileDescriptorSet binary image from gVisor's generated sandbox_options.pb.go."""

import re
import sys


def extract_go_string_const(file_path: str, const_name: str) -> bytes:
    with open(file_path, encoding="utf-8") as f:
        text = f.read()

    match = re.search(rf"const\s+{re.escape(const_name)}\s*=\s*", text)
    if not match:
        raise RuntimeError(f"{file_path}: missing constant {const_name}")

    out = bytearray()
    i = match.end()
    n = len(text)
    while i < n:
        while i < n and text[i] in " \t\r\n+":
            i += 1
        if i >= n or text[i] != '"':
            break
        i += 1
        while i < n and text[i] != '"':
            ch = text[i]
            if ch != "\\":
                out.extend(ch.encode("utf-8"))
                i += 1
                continue
            i += 1
            if i >= n:
                raise RuntimeError(f"{file_path}: incomplete string escape")
            esc = text[i]
            i += 1
            if esc == "a":
                out.append(0x07)
            elif esc == "b":
                out.append(0x08)
            elif esc == "f":
                out.append(0x0C)
            elif esc == "n":
                out.append(0x0A)
            elif esc == "r":
                out.append(0x0D)
            elif esc == "t":
                out.append(0x09)
            elif esc == "v":
                out.append(0x0B)
            elif esc == "\\":
                out.append(0x5C)
            elif esc == '"':
                out.append(0x22)
            elif esc == "x":
                out.append(int(text[i : i + 2], 16))
                i += 2
            elif "0" <= esc <= "7":
                out.append(int(esc + text[i : i + 2], 8))
                i += 2
            else:
                raise RuntimeError(f"{file_path}: unsupported Go escape \\{esc}")
        if i >= n or text[i] != '"':
            raise RuntimeError(f"{file_path}: unterminated string literal")
        i += 1
        nxt = i
        while nxt < n and text[nxt] in " \t\r\n":
            nxt += 1
        if nxt < n and text[nxt] == "+":
            i = nxt + 1
        else:
            break

    if not out:
        raise RuntimeError(f"{file_path}: constant {const_name} is empty")
    return bytes(out)


def wrap_file_descriptor_set(descriptor_proto: bytes) -> bytes:
    header = bytearray([0x0A])
    length = len(descriptor_proto)
    while length >= 0x80:
        header.append((length & 0x7F) | 0x80)
        length >>= 7
    header.append(length)
    return bytes(header) + descriptor_proto


def main() -> None:
    pb_go_path, out_path = sys.argv[1:3]
    const_name = "file_sandboxexec_proto_sandbox_options_proto_rawDesc"
    raw = extract_go_string_const(pb_go_path, const_name)
    wrapped = wrap_file_descriptor_set(raw)
    with open(out_path, "wb") as f:
        f.write(wrapped)


if __name__ == "__main__":
    main()
