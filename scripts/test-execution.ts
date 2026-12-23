import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

export { generatedEntrypoints } from "./test-generators.ts";

// A suite may be assigned to several mandatory jobs. These are execution
// requirements, never proof that every generated case actually ran.
export type Target = {
	match: RegExp;
	command: string;
	job: string;
	condition?: string;
	workflow?: string;
	body?: string;
};
const runner = `\${{ runner.os }}`;
const linux = "runner.os == 'Linux'";
const pkg =
	/^packages\/webtransport\/test\/(?!wasm\/)(?:.+\.test|helpers\/.+)\.ts$/;
const fork = (match: RegExp, command: string): Target[] => [
	{ match, command, job: "macos-rust-checks" },
	{ match, command, job: "windows-forks" },
	{ match, command, job: "linux-rust-checks" },
];
export const targets: Target[] = [
	{
		match: /^tools\/interop\/installed-browser-wasm\.ts$/,
		job: "wasm-installed-browsers",
		command: 'bun run "test:wasm-server:$BROWSER"',
		body: "23fc4a4d5c43dd455c5dda79b98296418a95c38608a16e6864eda3b02c79cbd6",
	},
	{
		match: /^crates\/wasm\//,
		job: "wasm-i686",
		command:
			"cargo test --manifest-path crates/wasm/Cargo.toml --target i686-unknown-linux-gnu",
	},
	{
		match: /^examples\/stream-limit\.test\.ts$/,
		job: "test",
		condition: linux,
		command: "bun test examples/stream-limit.test.ts",
	},
	{
		match:
			/^(?:(?:scripts|tools\/(?:load|bench|fuzz))\/.+|tools\/interop\/tests\/[^/]+)\.test\.ts$/,
		job: "test",
		condition: linux,
		command:
			"bun test scripts/ tools/load/ tools/bench/ tools/fuzz/ tools/interop/tests/*.test.ts",
	},
	{
		match: /^tools\/load\/soak-addon\.test\.ts$/,
		job: "test",
		condition: "runner.os == 'macOS'",
		command:
			'bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "darwin-live-descriptors" -- bun scripts/darwin-tooling-gate.ts',
	},
	{
		match: /^scripts\/check-defaults\.test\.py$/,
		job: "test",
		condition: linux,
		command: "python3 scripts/check-defaults.test.py",
		body: "fb96b4fb8dd610c48fd9fa482e0778315f2f3687bced8a0bdf4d94afc002e6e8",
	},
	{
		match: /^scripts\/check-codeql-results\.test\.py$/,
		job: "analyze",
		workflow: "codeql",
		command: "python3 -B scripts/check-codeql-results.test.py",
		body: "67498dfde8c884e121b9598ac3ea0a5e98da8521d9d8c9eb3b08de95c2b8a127",
	},
	{
		match: /^scripts\/test-codeql-transfer\.sh$/,
		job: "rust-database",
		workflow: "codeql",
		command: "bash scripts/test-codeql-transfer.sh",
	},
	{
		match: /^scripts\/install-wasm-ubuntu\.test\.sh$/,
		job: "wasm",
		command: "bash scripts/install-wasm-ubuntu.test.sh",
		body: "90e9976f65277a925ae9cc4199e44168e7f43fe3cba4481c16bea34d478bd791",
	},
	{
		match: /^scripts\/verify-firefox-ubuntu\.test\.sh$/,
		job: "wasm",
		command: "bash ../../scripts/verify-firefox-ubuntu.test.sh",
		body: "105620868b7c271f2b96e3a97f089d617dd4b33a03c3cc390dba9cacff483ce2",
	},
	{
		match: /^scripts\/verify-stream-progress\.mjs$/,
		job: "test",
		condition: linux,
		command: "node scripts/verify-stream-progress.mjs",
	},
	{
		// Compiled only with the `model` feature.
		match: /^crates\/ffi\/src\/ring_model_tests\.rs$/,
		job: "c-api",
		command:
			'bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name c-api-queue-model -- cargo test --locked -p webtransport-ffi --lib --features model model_tests',
	},
	{
		match: /^crates\/(core|ffi|uniffi|native|adversary|reference)\//,
		job: "test",
		condition: linux,
		command: `bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "cargo-test-${runner}" -- cargo test --workspace`,
	},
	{
		match: /^crates\/(core|ffi|uniffi|native|adversary|reference)\//,
		job: "macos-rust-checks",
		command: `bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "cargo-test-${runner}" -- cargo test --workspace`,
	},
	{
		match: /^crates\/(core|ffi|uniffi|native|adversary|reference)\//,
		job: "windows-rust-checks",
		command: `bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "cargo-test-${runner}" -- cargo test --workspace`,
	},
	{
		match: /^crates\/wasm\//,
		job: "linux-rust-checks",
		command: "cargo test --manifest-path crates/wasm/Cargo.toml",
	},
	...fork(
		/^vendor\/wtransport-fork\/wtransport\//,
		"cargo test --manifest-path vendor/wtransport-fork/Cargo.toml -p wtransport --features dangerous-configuration,self-signed,quinn",
	),
	...fork(
		/^vendor\/quinn-proto-fork\//,
		"cargo test --locked --manifest-path vendor/quinn-proto-fork/Cargo.toml",
	),
	{
		match: /^vendor\/wtransport-fork\/wtransport-proto\//,
		job: "linux-rust-checks",
		command:
			"cargo test --manifest-path vendor/wtransport-fork/Cargo.toml -p wtransport-proto --features async",
	},
	{
		match: pkg,
		job: "test",
		command: `bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "bun-test-${runner}" -- bun scripts/test-parallel.ts packages --ignore '**/test/wasm/**'`,
	},
	{
		match: /^packages\/webtransport\/test\/wasm\/.+\.test\.ts$/,
		job: "wasm",
		command:
			'bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name test-wasm -- bun run test:wasm',
	},
	{
		match: /^packages\/webtransport\/test\/(?:.+\.test|helpers\/.+)\.ts$/,
		job: "wasm",
		command: "bun scripts/test-parallel.ts packages",
		body: "a04ace509ae5a9b9b8556a7e147ebaca24d40909bb42be9548b61587577215a2",
	},
	{
		match: /^tools\/interop\/tests\/.+\.pw\.ts$/,
		job: "test",
		command:
			"cd tools/interop && bun install --frozen-lockfile && bun run install:browsers && bun run prepare:interop && bun run playwright test",
	},
	{
		match: /^tools\/interop\/tests-qpack\/.+\.pw\.ts$/,
		job: "test",
		condition: linux,
		command:
			"cd tools/interop && bun run playwright test -c playwright.qpack.config.ts",
	},
	{
		match: /^tools\/interop\/tests\/fault-matrix\.spec\.ts$/,
		job: "fault-matrix",
		command:
			"cd tools/interop && bun run playwright test -c playwright.fault.config.ts",
	},
	{
		match: /^tools\/interop\/tests-wasm\/.+\.spec\.ts$/,
		job: "wasm",
		command:
			"INTEROP_EVIDENCE=1 bun run playwright test -c playwright.wasm.config.ts",
		body: "2322660b92a3c53ff8633f140117881a87749241a8850f3f113b5e6a11396fec",
	},
	{
		match: /^tools\/interop\/tests-wasm\/.+\.spec\.ts$/,
		job: "wasm",
		command:
			"WASM_INTEROP_BROWSER=firefox bun run playwright test -c playwright.wasm.config.ts",
		body: "105620868b7c271f2b96e3a97f089d617dd4b33a03c3cc390dba9cacff483ce2",
	},
	{
		match: /^tools\/interop\/tests-wasm\/.+\.spec\.ts$/,
		job: "wasm-webkit",
		command:
			"WASM_INTEROP_BROWSER=webkit bun run playwright test -c playwright.wasm.config.ts",
		body: "8ced5f281d24626b03a0ff0029a4633e5263a564ff5aebd57666654e61a473f4",
	},
];
// Single-command targets require the entire run block. For composite steps
// also bind the reviewed Bash context so a heredoc or early exit fails.
function executes(raw: string | undefined, target: Omit<Target, "match">) {
	const run = raw?.trim();
	if (!run) return false;
	return target.body
		? run.split("\n").includes(target.command) &&
				createHash("sha256").update(run).digest("hex") === target.body
		: run === target.command;
}
type Gate = { if?: unknown; "continue-on-error"?: unknown };
type Job = Gate & { steps?: (Gate & { run?: string; shell?: string })[] };
type Workflow = { jobs: Record<string, Job> };
const readSource = (path: string) =>
	readFileSync(resolve(import.meta.dir, "..", path), "utf8");
export function executionManifest(
	suites: Map<string, string>,
	rules = targets,
	read = readSource,
) {
	const plans = new Map<string, Omit<Target, "match">[]>();
	const workflows = new Map<string, Workflow>();
	for (const { match, workflow = "test", ...binding } of rules) {
		const matched = Array.from(suites).filter(([, path]) => match.test(path));
		if (!matched.length) throw Error(`Stale execution target ${match}`);
		if (!workflows.has(workflow))
			workflows.set(
				workflow,
				Bun.YAML.parse(read(`.github/workflows/${workflow}.yml`)) as Workflow,
			);
		const job = workflows.get(workflow)?.jobs[binding.job];
		if (
			!job ||
			job.if !== undefined ||
			job["continue-on-error"] ||
			!job.steps?.some(
				(step) =>
					!step["continue-on-error"] &&
					step.if === binding.condition &&
					!step.shell &&
					executes(step.run, binding),
			)
		)
			throw Error(
				`Missing blocking execution in ${workflow}/${binding.job}: ${binding.command}`,
			);
		for (const [alias] of matched) {
			const rows = plans.get(alias) ?? [];
			rows.push({ workflow, ...binding });
			plans.set(alias, rows);
		}
	}
	for (const alias of suites.keys())
		if (!plans.has(alias)) throw Error(`No execution target for ${alias}`);
	return plans;
}
