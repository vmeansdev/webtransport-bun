"""Where a Rust test lives, now that the core and its N-API adapter are two crates."""
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def rust_test_kind(name):
    """Which crate's test binary holds a test: the N-API adapter's or the core's."""
    parts = name.split("::")
    adapter = ROOT / "crates/native/src"
    if (ROOT / f"crates/core/src/{parts[0]}.rs").is_file():
        held = len(parts) > 1 and (adapter / parts[0] / f"{parts[1]}.rs").is_file()
    else:
        held = (adapter / f"{parts[0]}.rs").is_file()
    return "native" if held else "core"
