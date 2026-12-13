import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";

import { contentProblems } from "../../scripts/release-evidence-content.ts";
import { fuzzCompletionOutput, publicFuzzReport } from "./release-report.ts";
import { printableOutput, runCommand } from "./release-smoke.ts";

const expectedTargets = {
	h3_frames: "h3",
	qpack_huffman: "qpack",
	der_metadata: "der",
	cert_pin_policy: "pin",
	handle_allocator: "handle",
	endpoint_event_dispatch: "event",
	event_encode: "bridge",
	limit_arithmetic: "limits",
};

type Workflow = {
	on: Record<string, unknown>;
	jobs: Record<
		string,
		{
			needs?: string[];
			"continue-on-error"?: boolean;
			steps: Array<{
				run?: string;
				uses?: string;
				with?: Record<string, unknown>;
				"continue-on-error"?: boolean;
			}>;
		}
	>;
};

describe("Task 14 fuzz release smoke", () => {
	test("declares all required targets and their source paths", () => {
		const manifest = Bun.TOML.parse(
			readFileSync(resolve(import.meta.dir, "Cargo.toml"), "utf8"),
		) as { bin: Array<{ name: string; path: string }> };
		expect(manifest.bin).toHaveLength(Object.keys(expectedTargets).length);
		for (const name of Object.keys(expectedTargets)) {
			expect(manifest.bin).toContainEqual(
				expect.objectContaining({ name, path: `fuzz_targets/${name}.rs` }),
			);
		}
	});

	test("records the configured command plan and fails on a tool failure", () => {
		// Fail every command deliberately. Only the private failure artifact may be written.
		const bin = mkdtempSync(resolve(tmpdir(), "wt-report-"));
		const out = resolve(bin, "fixture.json");
		try {
			for (const name of ["rustup", "bun", "llvm-symbolizer"]) {
				writeFileSync(
					resolve(bin, name),
					'#!/bin/sh\necho "$ASAN_SYMBOLIZER_PATH"\nexit 23\n',
					{ mode: 0o755 },
				);
			}
			const result = spawnSync(
				process.execPath,
				[resolve(import.meta.dir, "release-smoke.ts")],
				{
					env: {
						...process.env,
						PATH: bin + ":/bin:/usr/bin",
						FUZZ_SMOKE_ARTIFACT_OUT: out,
						FUZZ_SMOKE_DURATION_SECS: "7",
					},
					timeout: 10000,
					encoding: "utf8",
				},
			);
			expect(result.status, result.stderr).toBe(1);
			const report = JSON.parse(readFileSync(out, "utf8"));
			const pin = JSON.parse(
				readFileSync(
					resolve(import.meta.dir, "../../.github/release-toolchain.json"),
					"utf8",
				),
			).rust[0];
			expect(report.commandResults).toHaveLength(10);
			expect(report.fixedDurationSecs).toBe(7);
			for (const [target, corpus] of Object.entries(expectedTargets)) {
				const run = report.commandResults.find(
					(r: { command: string[] }) => r.command[6] === target,
				);
				expect(run).toMatchObject({
					timeoutMs: 37000,
					exitCode: 23,
					timedOut: false,
				});
				expect(run.command).toEqual([
					"rustup",
					"run",
					pin,
					"cargo",
					"fuzz",
					"run",
					target,
					"--fuzz-dir",
					".",
					"--sanitizer",
					"none",
					resolve(import.meta.dir, "corpora", corpus),
					"--",
					"-max_total_time=7",
					"-artifact_prefix=" +
						resolve(
							import.meta.dir,
							"../../.release-evidence/fuzz/crashes",
							target,
						) +
						"/",
					"-timeout=10",
					"-rss_limit_mb=4096",
					"-print_final_stats=1",
				]);
				expect(run.stdout.trim()).toBe(resolve(bin, "llvm-symbolizer"));
				expect(
					report.failures.some((reason: string) =>
						reason.startsWith(target + ": cargo-fuzz exited 23"),
					),
				).toBe(true);
			}
			expect(report.commandResults[8]).toMatchObject({
				command: [
					"rustup",
					"run",
					pin,
					"cargo",
					"test",
					"--manifest-path",
					"crates/wasm/Cargo.toml",
					"parsers_never_panic",
					"--",
					"--nocapture",
				],
				timeoutMs: 60000,
				exitCode: 23,
			});
			expect(report.commandResults[9]).toMatchObject({
				command: [
					"bun",
					"test",
					"packages/webtransport/test/wasm/limits/wasm-limits.test.ts",
					"--test-name-pattern",
					"WASM event decoder property harness",
				],
				timeoutMs: 30000,
				exitCode: 23,
			});
		} finally {
			rmSync(bin, { recursive: true, force: true });
		}
	}, 15000);

	test("a command ignoring TERM is stopped with KILL", async () => {
		const result = await runCommand(
			["/bin/sh", "-c", "trap '' TERM; echo ready; exec sleep 4"],
			{ timeoutMs: 250 },
		);
		expect(result).toMatchObject({
			timedOut: true,
			timeoutMs: 250,
			timeoutSignal: "SIGKILL",
			stdout: "ready\n",
			stdoutBytes: 6,
			stderrBytes: 0,
		});
		expect(result.exitCode).not.toBe(0);
	}, 6000);

	test("records command output without colour or control characters", async () => {
		// The v1.0.0-rc.5 evidence upload refused cargo's coloured stderr.
		const result = await runCommand(
			[
				"/bin/sh",
				"-c",
				'printf "%s|" "$CARGO_TERM_COLOR" "$NO_COLOR"; printf "\\033[1m\\033[33mwarning\\033[0m: x\\a\\n" 1>&2',
			],
			{ env: { CARGO_TERM_COLOR: "always" } },
		);
		expect(result.stdout).toBe("never|1|");
		expect(result.stderr).toBe("warning: x\uFFFD\n");
		expect(printableOutput("a\tb\r\nc\u001b]8;;http://x\u0007d")).toBe(
			"a\tb\r\ncd",
		);
		const lf = { libFuzzer: true };
		expect(
			printableOutput(
				"INFO: Loaded 1 PC tables (256 PCs): 256 [0x5594e485c248,0x5594e485d248), \nINFO: Loaded 1 modules   (5581 inline 8-bit counters): 5581 [0x55e27b9e38b8, 0x55e27b9e4e85), \n\tNEW_FUNC[1/4]: 0x5615858551b1 in parse",
				lf,
			),
		).toBe(
			"INFO: Loaded 1 PC tables (256 PCs): 256 [0x<addr>,0x<addr>), \nINFO: Loaded 1 modules   (5581 inline 8-bit counters): 5581 [0x<addr>,0x<addr>), \n\tNEW_FUNC[1/4]: 0x<addr> in parse",
		);
		expect(
			printableOutput(
				'#5\tNEW    cov: 679 ft: 680 corp: 2/34b lim: 17 exec/s: 0 rss: 42Mb L: 17/17 MS: 3 CMP-ChangeBinInt-CrossOver- DE: "\\000\\001"-\n#29\tREDUCE cov: 8 ft: 9 corp: 1/15b L: 15/15 MS: 5 ChangeBinInt-EraseBytes-\n#64\tpulse  cov: 8 ft: 9 corp: 1/15b',
				lf,
			),
		).toBe(
			"#5\tNEW    cov: 679 ft: 680 corp: 2/34b lim: 17 exec/s: 0 rss: 42Mb L: 17/17 MS: <elided>\n#29\tREDUCE cov: 8 ft: 9 corp: 1/15b L: 15/15 MS: <elided>\n#64\tpulse  cov: 8 ft: 9 corp: 1/15b",
		);
		// Look-alikes are untouched, even in cargo-fuzz output, and nothing is
		// rewritten in any other command's output.
		for (const line of [
			"error MS: 3 malformed records",
			"#7\tERROR details MS: 3 malformed records",
			"#7\tNEW details MS: 3 malformed records",
			"expected 0xdeadbeef12345678, received 0x0",
			"test frame at 0x5594e485c248 failed",
			"range [0x5594e485c248, 0x5594e485d248) overlaps",
			"\tNEW_FUNC 0x5615858551b1",
		]) {
			expect(printableOutput(line, lf)).toBe(line);
		}
		for (const line of [
			"INFO: Loaded 1 PC tables (256 PCs): 256 [0x5594e485c248,0x5594e485d248), ",
			"#5\tNEW    cov: 679 ft: 680 corp: 2/34b L: 17/17 MS: 3 CMP-",
		]) {
			expect(printableOutput(line)).toBe(line);
		}
	});

	test("settles deterministically when a timed-out command leaves descendant-held pipes open", async () => {
		const started = performance.now();
		const result = await runCommand(
			[
				"/bin/sh",
				"-c",
				[
					'trap "exit 0" TERM',
					"(sleep 3) &",
					"echo stdout-ready",
					"echo stderr-ready 1>&2",
					"while :; do sleep 1; done",
				].join("\n"),
			],
			{
				timeoutMs: 100,
				drainTimeoutMs: 100,
			},
		);
		const settledInMs = performance.now() - started;

		expect(result.timedOut).toBe(true);
		expect(result.timeoutSignal).toBe("SIGTERM");
		expect(result.drainTimedOut).toBe(true);
		expect(result.drainDurationMs).toBeGreaterThanOrEqual(100);
		expect(result.stdout).toContain("stdout-ready");
		expect(result.stderr).toContain("stderr-ready");
		expect(result.stdoutBytes).toBe(13);
		expect(result.stderrBytes).toBe(13);
		expect(settledInMs).toBeLessThan(2_000);
	});

	test("publishes completed work without copying a generated fuzz dictionary", () => {
		const final = [
			"Done 10765036 runs in 31 second(s)",
			"stat::number_of_executed_units: 10765036",
			"stat::peak_rss_mb:              46",
		];
		const stderr = [
			"###### Recommended dictionary. ######",
			String.raw`"*\206H,=\004\003\002" # Uses: 2468`,
			String.raw`"*\206H\316\035U\023\002" # Uses: 2217`,
			"###### End of recommended dictionary. ######",
			...final,
			"stat::unknown: free text",
		].join("\n");
		expect(fuzzCompletionOutput(stderr)).toBe(final.join("\n"));
		const command = ["/home/runner/work/repo/tools/fuzz/corpora/der"];
		const data = publicFuzzReport(
			{
				createdAt: "2026-12-12T18:00:00.000Z",
				fixedDurationSecs: 30,
				commandResults: [
					{
						command,
						exitCode: 0,
						timedOut: false,
						stderr: fuzzCompletionOutput(stderr),
						stderrBytes: stderr.length,
					},
				],
				failures: [],
			},
			"/home/runner/work/repo",
		);
		const proof = JSON.parse(new TextDecoder().decode(data));
		expect(proof.commandResults[0].command).toEqual([
			"<repo>/tools/fuzz/corpora/der",
		]);
		expect(proof.commandResults[0].stderrBytes).toBe(stderr.length);
		expect(
			contentProblems(
				[{ name: "release-smoke.json", data }],
				[{ match: "release-smoke.json", schema: "fuzz-release-smoke" }],
			),
		).toEqual([]);
	});

	test("names release fuzz coverage after the production code paths it actually executes", () => {
		const manifest = readFileSync(
			resolve(import.meta.dir, "Cargo.toml"),
			"utf8",
		);
		const readme = readFileSync(
			resolve(import.meta.dir, "README.md"),
			"utf8",
		).replace(/\s+/g, " ");

		expect(manifest).toContain('name = "handle_allocator"');
		expect(manifest).toContain('name = "endpoint_event_dispatch"');
		expect(manifest).toContain('name = "event_encode"');
		expect(manifest).toContain('name = "cert_pin_policy"');
		expect(manifest).not.toContain('name = "event_decode"');
		expect(readme).toContain("DER metadata parsing");
		expect(readme).toContain("certificate pin policy");
		expect(readme).toContain("HandleAllocator");
		expect(readme).toContain("WtEndpoint event dispatch");
		expect(readme).toContain("event encoding");
		expect(readme).not.toContain("does not directly fuzz");
	});

	test("the release and scheduled workflows make fuzz smoke blocking and artifacted", () => {
		const releaseWorkflow = readFileSync(
			resolve(import.meta.dir, "../../.github/workflows/release.yml"),
			"utf8",
		);
		const fuzzWorkflow = readFileSync(
			resolve(import.meta.dir, "../../.github/workflows/fuzz.yml"),
			"utf8",
		);
		const packageJson = readFileSync(
			resolve(import.meta.dir, "../../package.json"),
			"utf8",
		);

		const release = Bun.YAML.parse(releaseWorkflow) as Workflow;
		const scheduled = Bun.YAML.parse(fuzzWorkflow) as Workflow;
		expect(release.jobs.build?.needs).toContain("fuzz");
		expect(scheduled.on).toHaveProperty("workflow_dispatch");
		expect(scheduled.on.schedule).toBeArrayOfSize(1);
		for (const workflow of [release, scheduled]) {
			const job = workflow.jobs.fuzz;
			if (!job) throw new Error("Missing blocking job");
			expect(job["continue-on-error"] ?? false).toBe(false);
			const steps = job.steps;
			const smoke = steps.findIndex(
				(s) => s.run?.trim() === "bun run fuzz:release-smoke",
			);
			const scan = steps.findIndex(
				(s) =>
					s.run?.trim() ===
					"bun scripts/release-evidence.ts scan --schema fuzz-release-smoke --input .release-evidence/fuzz/release-smoke.json",
			);
			const upload = steps.findIndex(
				(s) =>
					s.uses?.startsWith("actions/upload-artifact@") &&
					s.with?.name === "fuzz-evidence",
			);
			expect(smoke).toBeGreaterThanOrEqual(0);
			expect(scan).toBeGreaterThan(smoke);
			expect(upload).toBeGreaterThan(scan);
			for (const index of [smoke, scan, upload])
				expect(steps[index]?.["continue-on-error"] ?? false).toBe(false);
			expect(steps[upload]?.with).toMatchObject({
				"retention-days": 90,
				"if-no-files-found": "error",
			});
			expect(String(steps[upload]?.with?.path).trim().split("\n")).toEqual([
				".release-evidence/fuzz/release-smoke.json",
				"tools/fuzz/corpora/",
			]);
		}
		expect(JSON.parse(packageJson).scripts["fuzz:release-smoke"]).toBe(
			"bun tools/fuzz/release-smoke.ts",
		);
	});

	test("docs and coverage workflow point at canonical evidence paths and preserve Rust JSON coverage", () => {
		const coverageWorkflow = readFileSync(
			resolve(import.meta.dir, "../../.github/workflows/coverage.yml"),
			"utf8",
		);
		const ciDoc = readFileSync(
			resolve(import.meta.dir, "../../docs/CI.md"),
			"utf8",
		);
		const testPlan = readFileSync(
			resolve(import.meta.dir, "../../docs/TESTPLAN.md"),
			"utf8",
		);

		const coverage = Bun.YAML.parse(coverageWorkflow) as Workflow;
		const commands = coverage.jobs.coverage?.steps.flatMap(
			(step) => step.run?.split("\n").map((line) => line.trim()) ?? [],
		);
		expect(commands).toContain(
			"bun scripts/test-parallel.ts packages --coverage-dir coverage/bun --together packages/webtransport/test/wasm",
		);
		expect(commands).toContain(
			"cargo llvm-cov --workspace --branch --json --output-path coverage/native-coverage.json",
		);
		expect(commands).toContain(
			"cargo llvm-cov --manifest-path crates/wasm/Cargo.toml --branch --json --output-path coverage/wasm-coverage.json",
		);
		expect(commands).toContain("BUN_LCOV_SOURCE=coverage/bun/lcov.info");
		expect(commands).toContain("cp coverage/lcov.info coverage/bun/lcov.info");
		expect(ciDoc).toContain(".release-evidence/fuzz/release-smoke.json");
		expect(testPlan).toContain(".release-evidence/fuzz/release-smoke.json");
		expect(testPlan).not.toContain("tools/fuzz/release-smoke-artifact.json");
	});

	test("release status names distributed scale as the authoritative 10k multisource harness", () => {
		const releaseStatus = readFileSync(
			resolve(import.meta.dir, "../../docs/RELEASE_1.0_STATUS.md"),
			"utf8",
		);

		expect(releaseStatus).toContain("distributed-scale.ts");
		expect(releaseStatus).toContain(
			".release-evidence/load/distributed-scale-artifact.json",
		);
		expect(releaseStatus).not.toContain("load-scale.ts");
		expect(releaseStatus).not.toContain("load-scale-artifact.json");
		expect(releaseStatus).not.toContain("load-scale-addon.ts");
	});
});
