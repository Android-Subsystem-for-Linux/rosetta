import os
import sys


def main() -> None:
    exe = os.path.realpath(sys.executable)
    assert sys.version_info[:2] == (3, 14), f"expected hermetic CPython 3.14, got {sys.version}"
    print(
        f"OK hermetic python {sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}: {exe}"
    )


if __name__ == "__main__":
    main()
