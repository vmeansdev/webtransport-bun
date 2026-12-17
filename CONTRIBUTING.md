# CONTRIBUTING.md

## Development setup
1) Install Bun >= 1.3.14 and jq for the executable release identity checks.
2) Install Rust 1.100.1 with rustup: `rustup toolchain install 1.100.1 --component rustfmt,clippy`
  - `rust-toolchain.toml` selects it inside the repository; it follows `rust` in `.github/release-toolchain.json`, the toolchain CI and releases build with. Newer stable releases fail `clippy -D warnings` on deprecations.
  - An exported `RUSTUP_TOOLCHAIN` (some version managers, such as mise, set it) overrides the file; use `cargo +1.100.1 ...` there.
3) Install dependencies:
- `bun install`
- `cargo fetch`
4) Install git hooks (required for pre-commit formatting):
- `bun run setup:hooks`
  - Hook runs `cargo fmt` + `cargo clippy --workspace -- -D clippy::all` on staged Rust files and Biome format on staged TS/JS files.

## Local build
- Build native addon: `bun run build:native` (uses napi-rs CLI; produces `webtransport-native.${platform}-${arch}.node`)
- Build the WASM engine: `bun run build:wasm:dist` (needs `wasm-bindgen-cli` at the version in `.github/release-toolchain.json` and an LLVM `clang` + `llvm-ar` that target wasm32; on macOS `brew install llvm` or any `llvm@NN` is found automatically, elsewhere set `CC_wasm32_unknown_unknown` / `AR_wasm32_unknown_unknown`). The build fails if ring's C code did not link.
- Run Bun tests:
  - `bun run test`
- Run Chromium interop tests (needs the native addon from `bun run build:native`):
  - `cd tools/interop && bun install && bun run install:browsers && bun run prepare:interop` (one-time; `prepare:interop` generates the test certificates)
  - `bun run test:interop` (from the repository root)

## Code quality
- TypeScript:
  - `bunx --bun biome format --write .` (the root `biome.json` limits this to project sources: build output, `node_modules`, scratch/evidence directories and tool-written JSON data are excluded)
  - `bunx --bun biome check <changed files>`
  - `bun run typecheck`
  - `bun scripts/check-api-surface.ts`: the public declarations of every
    entry point must match `docs/api-surface/`. When you change the public API
    on purpose, run `bun scripts/check-api-surface.ts --update`, review the
    diff of `docs/api-surface/` as you would the API change itself, and commit
    it in the same commit; add the CHANGELOG entry (breaking or additive). CI
    fails on any difference you did not commit. `bun run test:scripts` runs
    the same check along with the script's own tests.
- Rust:
  - `cargo fmt`
  - `cargo clippy --all-targets -- -D warnings`

## Branches
- Branch off `development` (`feature/*`, `fix/*`, `chore/*`) and open a pull request back into `development`; it is the default branch. Direct pushes to `development` and `main` are rejected, and a pull request merges once the required checks are green.
- `main` only receives release merges; `canary` and `nightly` are moved by CI. See docs/BRANCHING.md.

## Adding features
- Update docs/SPEC.md first (API/semantics)
- Add tests in `packages/webtransport/test/<area>/` (layout in docs/AGENT_WORKFLOW.md, "Source layout")
- Implement in Rust + JS wrapper
- Ensure limits/budgets/rate limits remain enforced

## Reporting security issues
- If you discover a vulnerability, do not open a public issue.
- Report it privately as described in SECURITY.md ("Security reporting"): GitHub private vulnerability reporting, with reproduction steps.
