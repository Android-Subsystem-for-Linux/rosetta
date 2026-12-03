import os
import sys

def main():
    exe = os.path.realpath(sys.executable)
    assert sys.version_info >= (3, 11), f"unexpected python version: {sys.version}"
    assert "ndk" in exe.lower() and "python3" in exe.lower(), (
        f"expected NDK bundled python3, got {exe}"
    )
    print(f"OK NDK python {sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}: {exe}")

if __name__ == "__main__":
    main()
