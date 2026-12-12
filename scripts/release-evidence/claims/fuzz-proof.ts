import pins from "../../../.github/release-toolchain.json" with {
	type: "json",
};
import { cargoFuzzTargets } from "../../../tools/fuzz/targets.ts";
import {
	completedFuzzRun,
	passedBunProperties,
	passedRustProperties,
} from "./fuzz-output.ts";
import { isObject, positiveInt } from "./proof-helpers.ts";

const CRASH_ROOT = ".release-evidence/fuzz/crashes";

type ExpectedCommand = {
	name: string;
	argv: string[];
	timeoutMs: number;
	completed: (stdout: string, stderr: string, durationMs: number) => boolean;
};

function expectedCommands(rust: string, seconds: number): ExpectedCommand[] {
	const cargo = ["rustup", "run", rust, "cargo"];
	return [
		...cargoFuzzTargets.map(
			({ name, corpus }): ExpectedCommand => ({
				name,
				argv: [
					...cargo,
					"fuzz",
					"run",
					name,
					"--fuzz-dir",
					".",
					"--sanitizer",
					"none",
					`<repo>/tools/fuzz/corpora/${corpus}`,
					"--",
					`-max_total_time=${seconds}`,
					`-artifact_prefix=<repo>/${CRASH_ROOT}/${name}/`,
					"-timeout=10",
					"-rss_limit_mb=4096",
					"-print_final_stats=1",
				],
				timeoutMs: seconds * 1000 + 30_000,
				completed: (_stdout, stderr, durationMs) =>
					completedFuzzRun(stderr, seconds, durationMs),
			}),
		),
		{
			name: "Rust parser properties",
			argv: [
				...cargo,
				"test",
				"--manifest-path",
				"crates/wasm/Cargo.toml",
				"parsers_never_panic",
				"--",
				"--nocapture",
			],
			timeoutMs: 60_000,
			completed: passedRustProperties,
		},
		{
			name: "Bun decoder properties",
			argv: [
				"bun",
				"test",
				"packages/webtransport/test/wasm/limits/wasm-limits.test.ts",
				"--test-name-pattern",
				"WASM event decoder property harness",
			],
			timeoutMs: 30_000,
			completed: (stdout, stderr) =>
				passedBunProperties(stdout, stderr, pins.bun),
		},
	];
}

function validSize(bytes: unknown): bytes is number {
	return Number.isSafeInteger(bytes) && (bytes as number) >= 0;
}

function corpusProblems(corpora: unknown): string[] {
	if (!Array.isArray(corpora)) return ["missing fuzz corpus inventory"];
	const problems: string[] = [];
	if (corpora.length !== cargoFuzzTargets.length)
		problems.push("corpus inventory must contain exactly the required targets");
	for (const { name, corpus, seeds } of cargoFuzzTargets) {
		const entries = corpora.filter(
			(entry) => isObject(entry) && entry.target === name,
		);
		if (entries.length !== 1 || !Array.isArray(entries[0].files)) {
			problems.push(`${name}: expected exactly one corpus inventory`);
			continue;
		}
		const prefix = `tools/fuzz/corpora/${corpus}/`;
		const files = new Map<string, number>();
		for (const file of entries[0].files) {
			if (
				!isObject(file) ||
				typeof file.path !== "string" ||
				!file.path.startsWith(prefix) ||
				!validSize(file.bytes)
			) {
				problems.push(`${name}: invalid corpus file or size`);
				break;
			}
			const relative = file.path.slice(prefix.length);
			if (
				relative.includes("\\") ||
				relative
					.split("/")
					.some((part) => !part || part === "." || part === "..") ||
				files.has(relative)
			) {
				problems.push(`${name}: invalid or duplicate corpus path`);
				break;
			}
			files.set(relative, file.bytes);
		}
		for (const seed of seeds)
			if (!positiveInt(files.get(seed)))
				problems.push(`${name}: missing or empty checked-in seed ${seed}`);
	}
	return problems;
}

function commandProblems(
	results: unknown,
	rust: string,
	seconds: number,
): string[] {
	if (!Array.isArray(results)) return ["missing fuzz command results"];
	const expected = expectedCommands(rust, seconds);
	const seen = new Set<string>();
	const problems: string[] = [];
	for (const [index, result] of results.entries()) {
		if (!isObject(result) || !Array.isArray(result.command)) {
			problems.push(`invalid fuzz command at commandResults[${index}]`);
			continue;
		}
		const argv = result.command;
		const command = expected.find(
			(c) =>
				argv.length === c.argv.length &&
				c.argv.every((arg, i) => argv[i] === arg),
		);
		if (!command) {
			problems.push(
				`unexpected fuzz command or arguments at commandResults[${index}]`,
			);
			continue;
		}
		if (seen.has(command.name))
			problems.push(`${command.name}: duplicate command`);
		seen.add(command.name);
		if (
			result.exitCode !== 0 ||
			result.timedOut !== false ||
			result.timeoutSignal !== null ||
			result.drainTimedOut !== false
		)
			problems.push(`${command.name}: command did not complete successfully`);

		const { durationMs, drainDurationMs, drainTimeoutMs, timeoutMs } = result;
		// The producer stops its command watchdog at exit and measures output
		// drain time separately. Its reported total includes both intervals.
		if (
			typeof durationMs !== "number" ||
			!Number.isFinite(durationMs) ||
			typeof drainDurationMs !== "number" ||
			!Number.isFinite(drainDurationMs) ||
			drainDurationMs < 0 ||
			!positiveInt(drainTimeoutMs) ||
			drainDurationMs > drainTimeoutMs ||
			timeoutMs !== command.timeoutMs
		) {
			problems.push(`${command.name}: invalid command or drain timing`);
			continue;
		}
		const executionMs = durationMs - drainDurationMs;
		if (executionMs <= 0 || executionMs > command.timeoutMs)
			problems.push(`${command.name}: invalid command or drain timing`);

		if (
			typeof result.stdout !== "string" ||
			typeof result.stderr !== "string" ||
			!validSize(result.stdoutBytes) ||
			!validSize(result.stderrBytes) ||
			(result.stdout.length > 0 && result.stdoutBytes === 0) ||
			(result.stderr.length > 0 && result.stderrBytes === 0) ||
			!command.completed(
				result.stdout.replaceAll("\r\n", "\n"),
				result.stderr.replaceAll("\r\n", "\n"),
				executionMs,
			)
		)
			problems.push(
				`${command.name}: output does not show the required completed work`,
			);
	}
	for (const command of expected)
		if (!seen.has(command.name))
			problems.push(`${command.name}: missing command`);
	return problems;
}

/** Validate the serialized public report at production and again at evidence import. */
export function fuzzReportProblems(doc: unknown): string[] {
	if (!isObject(doc)) return ["release-smoke.json is not an object"];
	const problems = corpusProblems(doc.corpora);
	if (!Array.isArray(doc.failures) || doc.failures.length > 0)
		problems.push("release-smoke.json records failures");
	if (doc.crashRoot !== CRASH_ROOT)
		problems.push("invalid fuzz crash directory");
	if (
		typeof doc.createdAt !== "string" ||
		!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,3})?Z$/.test(
			doc.createdAt,
		) ||
		!Number.isFinite(Date.parse(doc.createdAt))
	)
		problems.push("missing fuzz report timestamp");
	const { fixedDurationSecs: seconds, toolchain } = doc;
	if (!positiveInt(seconds))
		problems.push("expected a positive integral fuzz duration");
	if (!isObject(toolchain)) return [...problems, "missing fuzz toolchain"];
	const rust = toolchain.rust;
	const cargo =
		typeof toolchain.cargo === "string" &&
		/^cargo (\d+\.\d+\.\d+)(?: \([a-f0-9]+ \d{4}-\d{2}-\d{2}\))?$/.exec(
			toolchain.cargo,
		);
	if (
		typeof rust !== "string" ||
		!pins.rust.includes(rust) ||
		!cargo ||
		cargo[1] !== rust
	)
		problems.push("Rust and Cargo must match the pinned toolchain");
	if (
		!pins.cargoFuzz.some(
			(version) => toolchain.cargoFuzz === `cargo-fuzz ${version}`,
		)
	)
		problems.push("cargo-fuzz must match the pinned toolchain");
	if (
		typeof toolchain.llvmSymbolizer !== "string" ||
		(toolchain.llvmSymbolizer !== "[redacted-host-path]" &&
			!/(?:^|\/)llvm-symbolizer(?:\.exe)?$/.test(toolchain.llvmSymbolizer))
	)
		problems.push("missing llvm-symbolizer");
	if (typeof rust === "string" && positiveInt(seconds))
		problems.push(...commandProblems(doc.commandResults, rust, seconds));
	return problems;
}
