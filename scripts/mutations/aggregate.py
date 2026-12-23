"""Verify the union of disjoint mutation ledgers for one PR revision."""
import argparse
import json
from pathlib import Path
import re

from harness import CASES
from targets import ADDON, CONTAINED, RUST, TARGETS

# Pin the audit inventory independently of the executable manifest. A deleted
# or renumbered target must not shrink the expected evidence set.
LINUX = {389, 390, 535, 3604, *range(3720, 3725), 5620, 5621, 5742, 5758}
WINDOWS = {252, 393}
REQUIRED = {
    12, 40, 65, 82, 91, 142, 150, 161, 166, 231, 260, 261, 262,
    275, 286, 295, 356, 357, 360, 367, 368, 369, *range(482, 499),
    520, 678, 722, 792, 794, *range(1501, 1507), *range(1601, 1611), 1701, 1702, 1703,
    *range(1801, 1833), *range(1835, 1846), *range(1850, 1859), *range(1860, 1896), *range(1901, 2004),
    *range(2101, 2109),
    *range(5805, 5843),
    *range(5843, 5855),
    *range(5855, 5862),
    *range(5862, 5868),
    *range(5868, 5878),
    *range(5878, 5882),
    *range(5882, 5888),
    *range(5888, 5895),
    *range(5895, 5901),
    *range(5901, 5910),
    *range(5910, 5913),
    *range(5913, 5922),
    *range(5922, 5934),
    *range(5934, 5939),
    *range(5939, 5945),
    *range(5945, 5958),
    *range(5958, 5964),
    *range(5964, 5979),
    *range(5979, 5987),
    *range(2151, 2160),
    *range(2251, 2259),
    *range(2111, 2119),
    *range(2051, 2068),
    *range(2201, 2219),
    *range(2121, 2128),
    *range(2071, 2081),
    *range(2131, 2135),
    *range(2301, 2317),
    *range(2141, 2144),
    *range(2261, 2270),
    *range(2081, 2087),
    *range(2091, 2092),
    *range(2401, 2409),
    *range(2092, 2095),
    *range(2095, 2097),
    *range(2219, 2227),
    *range(2227, 2232),
    *range(2087, 2091),
    *range(2271, 2280),
    *range(2097, 2101),
    *range(2232, 2244),
    *range(2068, 2069),
    *range(2317, 2330),
    *range(2391, 2393),
    *range(2331, 2367),
    *range(2280, 2281),
    *range(2290, 2300),
    *range(2046, 2050),
    *range(2050, 2051),
    *range(2069, 2071),
    *range(2270, 2271),
    *range(2371, 2390),
    *range(2281, 2282),
    *range(2039, 2046),
    *range(2441, 2446),
    *range(2431, 2434),
    *range(2035, 2039),
    *range(2411, 2431),
    *range(2282, 2284),
    *range(2551, 2589),
    *range(2601, 2619),
    *range(2621, 2627),
    *range(2451, 2486),
    *range(2631, 2633),
    *range(2633, 2634),
    *range(2028, 2035),
    *range(2641, 2644),
    *range(2651, 2676),
    *range(2512, 2521),
    *range(2751, 2759),
    *range(2160, 2172),
    *range(2761, 2763),
    *range(2781, 2793),
    *range(2172, 2180),
    *range(2701, 2708),
    *range(2634, 2637),
    *range(2801, 2811),
    *range(2521, 2534),
    *range(2708, 2724),
    *range(2637, 2640),
    *range(2811, 2814),
    *range(2180, 2200),
    *range(2821, 2844),
    *range(2200, 2201),
    *range(2851, 2871),
    *range(2871, 2874),
    *range(2534, 2543),
    *range(2724, 2743),
    *range(2881, 2891),
    *range(2743, 2750),
    *range(2874, 2878),
    *range(2878, 2880),
    *range(2911, 2931),
    *range(2931, 2934),
    *range(3101, 3130),
    *range(3130, 3132),
    *range(3132, 3152),
    *range(3152, 3162),
    *range(3162, 3167),
    *range(3167, 3172),
    *range(3001, 3017),
    *range(2901, 2909),
    *range(3172, 3176),
    *range(3176, 3186),
    *range(3186, 3196),
    *range(3196, 3199),
    *range(3199, 3202),
    *range(3301, 3310),
    *range(3310, 3313),
    *range(3320, 3328),
    *range(3330, 3337),
    *range(3340, 3354),
    *range(3360, 3365),
    *range(3370, 3375),
    *range(3380, 3394),
    *range(3400, 3403),
    *range(3403, 3406),
    *range(3410, 3411),
    *range(3420, 3430),
    *range(3430, 3434),
    *range(3440, 3445),
    *range(3450, 3454),
    *range(3460, 3469),
    *range(3480, 3507),
    *range(3510, 3524),
    *range(3530, 3541),
    *range(3550, 3554),
    *range(3560, 3567),
    *range(3570, 3575),
    *range(3580, 3586),
    *range(3590, 3600),
    *range(3600, 3604),
    *range(3610, 3617),
    *range(3620, 3623),
    *range(3630, 3635),
    *range(3640, 3647),
    *range(3650, 3653),
    *range(3660, 3664),
    *range(3670, 3678),
    *range(3681, 3689),
    *range(3690, 3698),
    *range(3700, 3706),
    *range(3706, 3708),
    *range(3710, 3713),
    *range(3740, 3759),
    *range(3760, 3764),
    *range(3780, 3786),
    *range(90801, 90817),
    *range(90821, 90831),
    *range(3790, 3794),
    *range(3800, 3805),
    *range(3810, 3813),
    *range(3820, 3824),
    *range(3830, 3835),
    *range(3840, 3846),
    *range(3930, 3943),
    *range(3890, 3905),
    *range(3870, 3890),
    *range(3950, 3970),
    *range(3970, 3990),
    *range(3990, 4010),
    *range(3910, 3929),
    *range(4010, 4011),
    *range(4020, 4024),
    *range(4030, 4034),
    *range(4040, 4047),
    *range(4050, 4056),
    *range(4060, 4064),
    *range(4070, 4072),
    *range(4080, 4084),
    *range(4100, 4140),
    *range(4140, 4159),
    *range(4180, 4198),
    *range(4090, 4100),
    *range(4220, 4232),
    *range(4320, 4347),
    *range(4260, 4320),
    *range(4400, 4413),
    *range(4560, 4603),
    *range(4360, 4365),
    *range(4365, 4367),
    *range(4460, 4510),
    *range(4620, 4677),
    *range(4800, 4818),
    *range(4850, 4870),
    *range(4700, 4732),
    *range(4760, 4778),
    *range(4900, 4906),
    *range(4906, 4910),
    *range(4910, 4911),
    *range(4911, 4916),
    *range(4916, 4919),
    *range(4930, 4943),
    *range(4990, 5005),
    *range(4960, 4990),
    *range(5020, 5030),
    *range(5030, 5036),
    *range(5036, 5037),
    *range(5040, 5043),
    *range(5050, 5063),
    *range(5070, 5072),
    *range(5100, 5103),
    *range(5150, 5156),
    *range(5080, 5098),
    *range(5160, 5162),
    *range(5170, 5172),
    *range(5180, 5190),
    *range(5190, 5194),
    *range(5200, 5204),
    *range(5220, 5234),
    *range(5240, 5260),
    *range(5260, 5280),
    *range(5280, 5283),
    *range(5290, 5300),
    *range(5350, 5353),
    *range(5360, 5364),
    *range(5370, 5378),
    *range(5400, 5417),
    *range(5450, 5459),
    *range(5500, 5501),
    *range(5501, 5664),
    *range(5665, 5710),
    *range(5710, 5789),
    *range(5790, 5799),
    *range(5799, 5805),
} | LINUX | WINDOWS


def supported_ids(host):
    if host == "win32":
        return WINDOWS.copy()
    if host == "linux":
        return REQUIRED - WINDOWS
    if host == "darwin":
        return REQUIRED - LINUX - WINDOWS
    return set()


def unique_fields(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON field {key!r}")
        result[key] = value
    return result


def validate_row(row, revision):
    if not isinstance(row, dict):
        raise ValueError("expected a JSON object")
    number = row.get("id")
    if type(number) is not int or number not in REQUIRED:
        raise ValueError(f"unknown mutation ID {number!r}")
    if row.get("revision") != revision:
        raise ValueError(f"{number}: wrong revision")
    host = row.get("host")
    if number not in supported_ids(host):
        raise ValueError(f"{number}: unsupported host {host!r}")
    test = RUST[number][0] if number in RUST else ADDON[number][1]
    if row.get("target") != TARGETS[number][0] or row.get("test") != test:
        raise ValueError(f"{number}: incorrect target or test")
    if row.get("contained") is not (number in CONTAINED):
        raise ValueError(f"{number}: incorrect containment classification")
    if row.get("structural") is not (1501 <= number <= 1505):
        raise ValueError(f"{number}: incorrect structural classification")
    equivalent = number == 678
    phases = {"original": "pass", "inverted": "pass" if equivalent else "detected",
              "restored": "pass"}
    if row.get("phases") != phases:
        raise ValueError(f"{number}: unexpected phases {row.get('phases')!r}")
    if row.get("disposition") != ("equivalent" if equivalent else "killed"):
        raise ValueError(f"{number}: inconsistent disposition")
    if 5523 <= number <= 5544:
        digest = row.get("native_sha256")
        if (row.get("native_revision") != revision or not isinstance(digest, str)
                or not re.fullmatch(r"[a-f0-9]{64}", digest)):
            raise ValueError(f"{number}: missing native build identity")
    if number in CASES:
        path, _, _, _, _, diagnostic = CASES[number]
        hashes = row.get("hashes")
        if (not isinstance(hashes, dict) or set(hashes) != set(phases)
                or any(not isinstance(v, str) or not re.fullmatch("[a-f0-9]{64}", v)
                       for v in hashes.values())
                or hashes["original"] != hashes["restored"]
                or hashes["original"] == hashes["inverted"]):
            raise ValueError(f"{number}: missing mutation or restoration")
        exits = row.get("exits")
        if (row.get("diagnostic") != diagnostic or not isinstance(exits, dict)
                or any(type(v) is not int for v in exits.values())
                or exits != dict(original=0, inverted=101 if path.endswith(".rs") else 1, restored=0)):
            raise ValueError(f"{number}: missing causal exit or diagnostic")
    return number, host


def aggregate(revision, directories):
    if not re.fullmatch(r"[a-f0-9]{40}", revision):
        raise ValueError("expected a full lowercase commit SHA")
    if (set(TARGETS) != REQUIRED or (RUST.keys() | ADDON.keys()) != REQUIRED
            or RUST.keys() & ADDON.keys()):
        raise ValueError("manifest differs from the required mutation inventory")
    evidence = {}
    for directory in directories:
        path = directory / "results.jsonl"
        host = None
        with path.open(encoding="utf-8") as ledger:
            for index, line in enumerate(ledger, 1):
                try:
                    row = json.loads(line, object_pairs_hook=unique_fields)
                    number, observed = validate_row(row, revision)
                    if host is not None and observed != host:
                        raise ValueError("multiple hosts in one ledger")
                    if number in evidence:
                        raise ValueError(f"duplicate mutation ID {number}")
                    host = observed
                    evidence[number] = row
                except ValueError as exc:
                    raise ValueError(f"{path}:{index}: {exc}") from exc
        if host is None:
            raise ValueError(f"{path}: empty ledger")
    missing = REQUIRED - evidence.keys()
    if missing:
        raise ValueError(f"missing mutation IDs {sorted(missing)}")
    if len({evidence[n]["native_sha256"] for n in range(5523, 5545)}) != 1:
        raise ValueError("neighbors native build identity drift")
    return [evidence[key] for key in sorted(evidence)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--revision", required=True)
    parser.add_argument("directories", type=Path, nargs="+")
    args = parser.parse_args()
    try:
        results = aggregate(args.revision, args.directories)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    for row in results:
        print(json.dumps(row, sort_keys=True))


if __name__ == "__main__":
    main()
