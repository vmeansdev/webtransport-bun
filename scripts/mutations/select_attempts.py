"""Stage the latest upload for every shard without consulting outcomes."""
import json
from pathlib import Path
import re


def stage(root, destination, expected):
    latest = {}
    for entry in root.iterdir():
        match = re.fullmatch(r"(probes-.+)-attempt-([1-9][0-9]*)", entry.name)
        if not match or match[1] not in expected or not entry.is_dir() or entry.is_symlink():
            raise ValueError(f"unexpected shard upload: {entry}")
        name, attempt = match[1], int(match[2])
        if name not in latest or attempt > latest[name][0]:
            latest[name] = (attempt, entry)
    missing = expected - latest.keys()
    if missing:
        raise ValueError(f"missing shards: {sorted(missing)}")
    destination.mkdir()
    for name, (_, entry) in sorted(latest.items()):
        # Never fall back to a previous pass if the latest ledger is invalid.
        print(f"{name} <- {entry.name}")
        entry.rename(destination / name)


if __name__ == "__main__":
    inventory = json.loads(Path(__file__).with_name("workflow-ids.json").read_text())
    stage(Path("attempts"), Path("evidence"), {"probes-" + key for key in inventory})
