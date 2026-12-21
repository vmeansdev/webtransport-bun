# Production defaults register

[registry.json](registry.json) records public limits, native and WASM implementation controls and resource invariants. Each entry identifies the source expression, scope, units, effective value, evidence, engineering motivation, trade-off and reason to revisit it. An origin is the Git revision responsible for the anchored declaration, following moved code where Git can identify it. It may postdate the original design decision. Motivations describe the engineering purpose. They do not attribute intent to a historical author.

The initial register is a **source audit**. Uncalibrated values carry no capacity promise. This distinction matters for the 2,000-session cap, which bounds admission without guaranteeing memory for 2,000 busy sessions. Do not multiply a rate by the session count without checking whether sessions share one IP bucket. Handshake burst also constrains concurrent admission. The native server has a separate prefix bucket. The WASM rate names and scope differ.

The native client normally receives the public 60,000 ms idle setting and derives a 20,000 ms keepalive. The lower-level 30,000 ms idle fallback applies when that setting is absent. Client and server clamps differ. At the same public idle value the WASM client uses 3,000 ms. Peer negotiation and activity determine observed expiry. See [the specification](../SPEC.md) and [operating guidance](../OPERATIONS.md).

## Scope and limits

[inventory.json](inventory.json) covers whole files, including dependencies, transport forks, test code within monitored trees and the guard itself. It also lists possible defaults such as named constants, fallback expressions and capacity initializers. Candidates include non-defaults such as protocol identifiers. The register is a reviewed subset. A file fingerprint catches changes even when the candidate extractor cannot parse a macro or multiline expression. It cannot determine whether an arbitrary edit introduces a hidden default. Reviewers must check that distinction, including newly added source roots.

The Linux test job retains this directory as a revision-specific artifact. It checks full source coverage and literal values, including arithmetic in supported declarations. For derived settings it checks the anchored expressions. Runtime negotiation, OS clamps, hidden defaults in external binaries and application sizing need independent measurements. A valid register does not establish that the current settings are optimal.

## Reviewing changes

1. Run `python3 scripts/check-defaults.py` from the repository root in a checkout with complete history. Inspect each changed source and its fallback paths.
2. Update the register for changed defaults, including engineering justification, confidence and origin. For a newly introduced value, commit the source first locally so its revision is available to the following registry commit. Never use a future commit hash. Keep the two changes together in the reviewed branch.
3. Generate a proposed inventory with `python3 scripts/check-defaults.py --snapshot > docs/defaults/inventory.json`. Inspect the diff. Regeneration alone cannot satisfy the comparison gate.
4. In [reviews.json](reviews.json) record a separate decision and reason for each changed file and changed record. Keys begin with `file/` followed by the path or `id/` followed by the entry ID. Use `registered` for changed settings, `no-default` for reviewed file edits that change no setting, or `removed` for deleted files and entries. Treat a rename as removal and addition. Each reason must explain the specific change. The digest is SHA-256 of the current inventory row or register entry serialized using Python `json.dumps(value, sort_keys=True, separators=(",", ":"))` in UTF-8. For removals use the digest of JSON `null`.
5. Run `python3 scripts/check-defaults.test.py` and `python3 scripts/check-defaults.py --base "$(git merge-base origin/development HEAD)"`. CI uses the PR base, previous push commit, or first parent on manual runs, tags and new branches. Missing comparison history fails the gate.

The initial registration permits only the production file set reviewed at `59dc99adff6015f5791025292459b6bca470238a`. Review notes do not replace independent code review. Protect the workflow and checker through branch review because a repository script cannot prevent its own removal.

## Evidence freshness

The fingerprint includes load methodology, benchmark tooling, reference generators, workflow inputs and monitored implementation files. Any edit invalidates calibrated rows until they are revalidated or marked uncalibrated. A partial or validated row must supply a `calibration` object containing the printed `fingerprint`, exact `runtime`, `allocator`, `method`, `platform`, full Git `revision` and SHA-256 `artifact` of retained raw evidence. A binary or OS change outside the repository requires a fresh deployment check against the recorded environment. The static check cannot see that change.
