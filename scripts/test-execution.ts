import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import ts from "typescript";

// A suite may be assigned to several mandatory jobs. These are execution
// requirements, never proof that every generated case actually ran.
export type Target = {
	match: RegExp;
	command: string;
	job: string;
	condition?: string;
	workflow?: string;
};
const runner = `\${{ runner.os }}`;
const linux = "runner.os == 'Linux'";
const pkg =
	/^packages\/webtransport\/test\/(?!wasm\/)(?:.+\.test|helpers\/.+)\.ts$/;
const fork = (match: RegExp, command: string): Target[] => [
	{ match, command, job: "test", condition: "runner.os != 'Windows'" },
	{ match, command, job: "windows-forks" },
];
export const targets: Target[] = [
	{
		match: /^tools\/interop\/installed-browser-wasm\.ts$/,
		job: "wasm-installed-browsers",
		command: 'bun run "test:wasm-server:$BROWSER"',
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
		match: /^scripts\/check-defaults\.test\.py$/,
		job: "test",
		condition: linux,
		command: "python3 scripts/check-defaults.test.py",
	},
	{
		match: /^scripts\/check-codeql-results\.test\.py$/,
		job: "analyze",
		workflow: "codeql",
		command: "python3 -B scripts/check-codeql-results.test.py",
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
	},
	{
		match: /^scripts\/verify-firefox-ubuntu\.test\.sh$/,
		job: "wasm",
		command: "bash ../../scripts/verify-firefox-ubuntu.test.sh",
	},
	{
		match: /^scripts\/verify-stream-progress\.mjs$/,
		job: "test",
		condition: linux,
		command: "node scripts/verify-stream-progress.mjs",
	},
	{
		match: /^crates\/(native|adversary|reference)\//,
		job: "test",
		command: `bun scripts/record-command.ts --out "$RUNNER_TEMP/release-evidence" --name "cargo-test-${runner}" -- cargo test --workspace`,
	},
	{
		match: /^crates\/wasm\//,
		job: "test",
		condition: linux,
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
		job: "test",
		condition: linux,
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
	},
	{
		match: /^tools\/interop\/tests-wasm\/.+\.spec\.ts$/,
		job: "wasm",
		command:
			"WASM_INTEROP_BROWSER=firefox bun run playwright test -c playwright.wasm.config.ts",
	},
	{
		match: /^tools\/interop\/tests-wasm\/.+\.spec\.ts$/,
		job: "wasm-webkit",
		command:
			"WASM_INTEROP_BROWSER=webkit bun run playwright test -c playwright.wasm.config.ts",
	},
];
type Job = {
	if?: unknown;
	"continue-on-error"?: unknown;
	steps?: { if?: unknown; run?: string; "continue-on-error"?: unknown }[];
};
type Workflow = { jobs: Record<string, Job> };
export function executionManifest(
	suites: Map<string, string>,
	rules = targets,
	read = (path: string) =>
		readFileSync(resolve(import.meta.dir, "..", path), "utf8"),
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
					step.run?.split("\n").some((line) => line.trim() === binding.command),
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

// Helpers are not matched by Bun's test-file glob. Require their actual
// registration sites for each server instead of treating the helper as a test.
export function generatedEntrypoints(
	suites: Map<string, string>,
	read = (path: string) =>
		readFileSync(resolve(import.meta.dir, "..", path), "utf8"),
) {
	const files = new Map<string, string[]>();
	for (const [alias, path] of suites) {
		if (!alias.startsWith("helpers/")) continue;
		const name = alias.slice("helpers/".length, -3);
		const calls: string[] = [];
		for (const [key, file] of suites) {
			if (
				!file.endsWith(".test.ts") ||
				!file.startsWith("packages/webtransport/test/")
			)
				continue;
			const src = read(file);
			if (!src.includes(name)) continue;
			const ast = ts.createSourceFile(file, src, ts.ScriptTarget.Latest, true);
			const imported = ast.statements.some(
				(statement) =>
					ts.isImportDeclaration(statement) &&
					ts.isStringLiteral(statement.moduleSpecifier) &&
					[`../helpers/${name}.js`, `../helpers/${name}.ts`].includes(
						statement.moduleSpecifier.text,
					) &&
					!statement.importClause?.isTypeOnly,
			);
			if (!imported) continue;
			if (name === "fin-ack-suite" || name === "blocked-write-cases") {
				const server = key.endsWith("-native-server")
					? "native"
					: key.endsWith("-wasm-server")
						? "wasm"
						: undefined;
				if (!server) continue;
				let invoked = false;
				let filtered = name !== "blocked-write-cases";
				function visit(node: ts.Node) {
					if (
						ts.isBinaryExpression(node) &&
						node.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken &&
						node.left.getText(ast) === "c.server" &&
						ts.isStringLiteral(node.right) &&
						node.right.text === server
					)
						filtered = true;
					if (ts.isCallExpression(node) && ts.isIdentifier(node.expression)) {
						const arg = node.arguments[0];
						if (
							name === "fin-ack-suite" &&
							node.expression.text === "describeCloseWaitsForFinAck" &&
							arg &&
							ts.isStringLiteral(arg) &&
							arg.text === server
						)
							invoked = true;
						if (
							name === "blocked-write-cases" &&
							node.expression.text === "runCase" &&
							arg &&
							ts.isIdentifier(arg) &&
							arg.text === "c"
						)
							invoked = true;
					}
					ts.forEachChild(node, visit);
				}
				visit(ast);
				if (!invoked || !filtered) continue;
			}
			calls.push(file);
		}
		if (!calls.length) throw Error(`No registered consumer of ${path}`);
		if (name === "fin-ack-suite" || name === "blocked-write-cases")
			for (const engine of ["native", "wasm"])
				if (!calls.some((file) => file.endsWith(`-${engine}-server.test.ts`)))
					throw Error(`Missing ${engine} generator for ${alias}`);
		files.set(alias, calls);
	}
	return files;
}
