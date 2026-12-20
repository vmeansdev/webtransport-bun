import { describe, expect, it } from "bun:test";
import { validateClaimProof } from "../../../../scripts/release-claims.ts";
import { fuzzReportProblems } from "../../../../scripts/release-evidence/claims/fuzz-proof.ts";
import {
	fuzzSmoke,
	PROJECT_ROOT,
	registered,
} from "../helpers/release-evidence-setup.ts";

type Report = ReturnType<typeof fuzzSmoke>;

function command(report: Report, arg: string) {
	const record = report.commandResults.find((r) => r.command.includes(arg));
	if (!record) throw new Error(`fixture command is missing: ${arg}`);
	return record;
}

function corpus(report: Report) {
	const inventory = report.corpora.find((c) => c.target === "h3_frames");
	if (!inventory?.files[0]) throw new Error("H3 fixture seed is missing");
	return { inventory, seed: inventory.files[0] };
}

function rejects(change: (report: Report) => void, diagnostic: string) {
	const report = fuzzSmoke();
	change(report);
	expect(fuzzReportProblems(report).join("\n")).toContain(diagnostic);
}

describe("fuzz release proof", () => {
	it("accepts the pinned Bun version in any ordering of the required records", () => {
		const report = fuzzSmoke();
		expect(fuzzReportProblems(report)).toEqual([]);
		command(report, "bun").stdout = "bun test v1.5.0 (abcdef123)";
		report.commandResults.reverse();
		report.corpora.reverse();
		expect(fuzzReportProblems(report)).toEqual([]);
	});

	it("rejects decoder evidence from unsupported Bun lines", () => {
		for (const version of ["1.3.14", "1.4.5", "1.6.0"]) {
			rejects((report) => {
				command(report, "bun").stdout = `bun test v${version} (abcdef123)`;
			}, "Bun decoder properties: output does not show the required completed work");
		}
	});

	it("applies the workload proof and run provenance when the claim is imported", () => {
		const claim = registered("fuzz-gates");
		const report = fuzzSmoke();
		const check = (producerKind: "local" | "github-actions") =>
			validateClaimProof(claim, {
				root: PROJECT_ROOT,
				commit: "a".repeat(40),
				producerKind,
				members: [
					{
						name: "release-smoke.json",
						data: new TextEncoder().encode(JSON.stringify(report)),
					},
				],
			}).join("\n");
		expect(check("local")).toContain("GitHub Actions run");
		expect(check("github-actions")).toBe("");
		report.commandResults = [command(report, "bun")];
		expect(check("github-actions")).toContain("h3_frames: missing command");
	});

	it("requires exactly one of every target and property command", () => {
		rejects((r) => {
			r.commandResults = [command(r, "bun")];
		}, "h3_frames: missing command");
		rejects((r) => {
			r.commandResults.pop();
		}, "Bun decoder properties: missing command");
		rejects((r) => {
			r.commandResults.push(command(r, "h3_frames"));
		}, "h3_frames: duplicate command");
		rejects((r) => {
			r.commandResults.push({
				...command(r, "bun"),
				command: ["bun", "--version"],
			});
		}, "unexpected fuzz command");
	});

	it("requires the target's corpus, duration, final statistics and options on the actual argv", () => {
		for (const [original, replacement] of [
			["<repo>/tools/fuzz/corpora/h3", "<repo>/tools/fuzz/corpora/qpack"],
			["-max_total_time=30", "-max_total_time=1"],
			["-print_final_stats=1", "-print_final_stats=0"],
			["-timeout=10", "-timeout=0"],
			["-rss_limit_mb=4096", "-rss_limit_mb=0"],
			["1.100.1", "stable"],
		] as const) {
			rejects((r) => {
				const c = command(r, "h3_frames");
				c.command = c.command.map((arg) =>
					arg === original ? replacement : arg,
				);
			}, "h3_frames: missing command");
		}
		rejects((r) => {
			command(r, "parsers_never_panic").command.push("--list");
		}, "Rust parser properties: missing command");
		rejects((r) => {
			command(r, "bun").command.pop();
		}, "Bun decoder properties: missing command");
		rejects((r) => {
			r.fixedDurationSecs = 0;
		}, "positive integral fuzz duration");
	});

	it("requires every target's checked-in seed inventory", () => {
		rejects((r) => {
			r.corpora.pop();
		}, "limit_arithmetic: expected exactly one corpus");
		rejects((r) => {
			r.corpora.push(corpus(r).inventory);
		}, "h3_frames: expected exactly one corpus");
		rejects((r) => {
			r.corpora.push({ target: "unrelated", files: [] });
		}, "exactly the required targets");
		rejects((r) => {
			corpus(r).inventory.files.length = 0;
		}, "missing or empty checked-in seed");
		rejects((r) => {
			corpus(r).seed.bytes = 0;
		}, "missing or empty checked-in seed");
		rejects((r) => {
			corpus(r).seed.path = "tools/fuzz/corpora/h3/other";
		}, "missing or empty checked-in seed");
		rejects((r) => {
			corpus(r).seed.path = "tools/fuzz/corpora/qpack/other";
		}, "invalid corpus file");
		rejects((r) => {
			corpus(r).seed.path = "tools/fuzz/corpora/h3/../other";
		}, "invalid or duplicate corpus path");
		rejects((r) => {
			const { inventory, seed } = corpus(r);
			inventory.files.push(seed);
		}, "duplicate corpus path");
	});

	it("requires measured work for the full fuzz budget and consistent final statistics", () => {
		for (const stderr of [
			"",
			"Done 0 runs in 31 second(s)\nstat::number_of_executed_units: 0",
			"Done 31000 runs in 0 second(s)\nstat::number_of_executed_units: 31000",
			"Done 31000 runs in 1 second(s)\nstat::number_of_executed_units: 31000",
			"Done 31000 runs in 50 second(s)\nstat::number_of_executed_units: 31000",
			"Done 31000 runs in 31 second(s)",
			"Done 31000 runs in 31 second(s)\nstat::number_of_executed_units: 0",
		]) {
			rejects((r) => {
				command(r, "h3_frames").stderr = stderr;
			}, "h3_frames: output");
		}
		rejects((r) => {
			command(r, "h3_frames").durationMs = 100;
		}, "h3_frames: output");
	});

	it("requires positive counts from the named Rust parser and Bun decoder properties", () => {
		const baseline = fuzzSmoke();
		const rust = command(baseline, "parsers_never_panic").stdout;
		const bun = command(baseline, "bun").stderr;
		for (const stdout of [
			"test result: ok. 2 passed; 0 failed;",
			"running 0 tests\ntest result: ok. 0 passed; 0 failed;",
			rust.replace("running 2", "running 0"),
			`${rust}\ntest extra ... FAILED`,
			rust.replace("2 passed", "1 passed"),
			rust.replace("0 failed", "1 failed"),
			rust.replace("parsers_never_panic_on_random_input", "unrelated"),
		]) {
			rejects((r) => {
				command(r, "parsers_never_panic").stdout = stdout;
			}, "Rust parser properties: output");
		}
		for (const stderr of [
			" 2 pass\n 0 fail\nRan 2 tests across 1 file.",
			" 0 pass\n 0 fail\nRan 0 tests across 1 file.",
			`${bun}\n(fail) extra`,
			bun.replace("2 pass", "0 pass"),
			bun.replace("0 fail", "1 fail"),
			bun.replace("Ran 2 tests", "Ran 1 test"),
			bun.replace("preserves host-token release", "unrelated"),
		]) {
			rejects((r) => {
				command(r, "bun").stderr = stderr;
			}, "Bun decoder properties: output");
		}
	});

	it("requires the pinned Rust, Cargo, cargo-fuzz and Bun versions", () => {
		rejects((r) => {
			r.toolchain.rust = "stable";
		}, "Rust and Cargo must match");
		rejects((r) => {
			r.toolchain.cargo = "cargo 0.0.1";
		}, "Rust and Cargo must match");
		rejects((r) => {
			r.toolchain.cargoFuzz = "cargo-fuzz 0.0.1";
		}, "cargo-fuzz must match");
		rejects((r) => {
			command(r, "bun").stdout = "bun test v0.0.1";
		}, "Bun decoder properties: output");
	});

	it("requires successful exits, trustworthy timing and completed output drains", () => {
		rejects((r) => {
			r.failures.push("command failed");
		}, "records failures");
		for (const change of [
			{ exitCode: 1 },
			{ timedOut: true },
			{ timeoutSignal: "SIGTERM" },
			{ drainTimedOut: true },
		]) {
			rejects((r) => {
				Object.assign(command(r, "bun"), change);
			}, "did not complete successfully");
		}
		for (const change of [
			{ durationMs: 0 },
			{ durationMs: { toString: "invalid" } },
			{ durationMs: 40_000 },
			{ timeoutMs: 90_000 },
			{ drainDurationMs: 4000 },
		]) {
			rejects((r) => {
				Object.assign(command(r, "bun"), change);
			}, "invalid command or drain timing");
		}
	});
});

it("accepts the real Bun decoder transcript only with both distinct passing properties", async () => {
	const { passedBunProperties } = await import(
		"../../../../scripts/release-evidence/claims/fuzz-output.ts"
	);
	const result = Bun.spawnSync(
		[
			process.execPath,
			"test",
			"packages/webtransport/test/wasm/limits/wasm-limits.test.ts",
			"--test-name-pattern",
			"WASM event decoder property harness",
		],
		{
			cwd: PROJECT_ROOT,
			env: { ...process.env, FORCE_COLOR: "0", NO_COLOR: "1" },
			timeout: 30000,
		},
	);
	expect(result.exitCode).toBe(0);
	const actual = result.stderr.toString();
	const accepts = (log: string) =>
		passedBunProperties(result.stdout.toString(), log, [Bun.version]);
	expect(accepts(actual)).toBe(true);
	const cases = actual.split("\n").filter((line) => line.startsWith("(pass) "));
	expect(cases.length).toBeGreaterThanOrEqual(2);
	for (const prefix of ["ignores arbitrary", "preserves host-token"]) {
		const line = cases.find((s) => s.includes(prefix));
		const other = cases.find((s) => !s.includes(prefix));
		if (!line || !other) throw new Error("missing required decoder property");
		for (const replacement of [
			"",
			line.replace("(pass)", "(skip)"),
			line.replace("(pass)", "(fail)"),
			other,
			line.replace(prefix, "unrelated"),
		]) {
			expect(accepts(actual.replace(line, replacement))).toBe(false);
		}
	}
}, 35000);
