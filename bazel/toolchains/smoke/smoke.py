import os
import sys


def main() -> None:
    exe = os.path.realpath(sys.executable)
    expect = os.environ.get("EXPECTED_PYTHON_ENV", "ndk")
    assert sys.version_info >= (3, 11), f"unexpected python version: {sys.version}"
    if expect == "rbe":
        assert exe.startswith("/usr/bin/python3"), f"expected RBE container python3, got {exe}"
    else:
        assert "ndk" in exe.lower() and "python3" in exe.lower(), (
            f"expected NDK bundled python3, got {exe}"
        )
    print(
        f"OK {expect} python {sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}: {exe}"
    )


if __name__ == "__main__":
    main()
