import { afterEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { Duplex } from "node:stream";
import {
	type ApprovedBaselines,
	type BenchmarkRun,
	baselineArtifactStatusMessage,
	benchmarkBindingFailures,
	compareAgainstBaseline,
	DEFAULT_ARTIFACT_PATH,
	REQUIRED_BENCHMARK_METRICS,
	runCommand,
	sampleSummary,
	studentTCritical95,
	toolchainHash,
	validateApprovedBaselineContext,
	validateBenchmarkRuns,
} from "./bench-lib.ts";
import { echoRound } from "./stream-throughput.ts";

const ROOT = resolve(import.meta.dir, "../..");
const TEMP_ROOTS: string[] = [];

afterEach(() => {
	for (const root of TEMP_ROOTS.splice(0)) {
		rmSync(root, { recursive: true, force: true });
	}
});

describe("Task 14 benchmark evidence", () => {
	test("uses a small-sample confidence interval instead of a normal approximation", () => {
		const summary = sampleSummary([1, 2, 3, 4, 5]);

		// df 4, two-sided 95% critical value 2.776445, standard error sqrt(0.5).
		expect(summary.mean).toBe(3);
		expect(summary.stddev).toBe(1.581);
		expect(summary.ci95Low).toBe(1.037);
		expect(summary.ci95High).toBe(4.963);
	});

	test("uses exact Student-t critical values beyond the lookup table", () => {
		expect(studentTCritical95(61)).toBeCloseTo(2.000297822, 6);
		expect(studentTCritical95(121)).toBeCloseTo(1.979930405, 6);
	});

	test("requires every metric in the release plan", () => {
		const required = [
			"handshake-p50-ms",
			"handshake-p95-ms",
			"handshake-p99-ms",
			"datagram-throughput-dgrams-per-sec",
			"datagram-loss-ratio",
			"stream-throughput-mbps",
			"event-loop-delay-p99-ms",
			"cpu-user-ms",
			"peak-rss-mib",
			"close-latency-p99-ms",
		];

		expect([...REQUIRED_BENCHMARK_METRICS].sort()).toEqual(
			[...required].sort(),
		);
		const all = requiredRuns();
		expect(validateBenchmarkRuns(all)).toEqual([]);
		for (const metric of required)
			expect(
				validateBenchmarkRuns(all.filter((run) => run.name !== metric)),
			).toContain(`missing required benchmark metric ${metric}`);
	});

	test("writes benchmark evidence outside tools", () => {
		expect(DEFAULT_ARTIFACT_PATH).toBe(
			resolve(ROOT, ".release-evidence/bench/bench-regress-artifact.json"),
		);
	});

	test("rejects non-finite samples before they can serialize as null", () => {
		expect(() => sampleSummary([1, Number.NaN])).toThrow("finite");
		expect(() => sampleSummary([Number.POSITIVE_INFINITY])).toThrow("finite");
	});

	test("rejects missing and semantically invalid required metrics", () => {
		const runs = requiredRuns();
		expect(validateBenchmarkRuns(runs.slice(1))).toContain(
			"missing required benchmark metric handshake-p50-ms",
		);

		const invalidLoss = runs.map((run) =>
			run.name === "datagram-loss-ratio" ? benchmarkRun(run.name, 1.1) : run,
		);
		expect(validateBenchmarkRuns(invalidLoss)).toContain(
			"datagram-loss-ratio: sample 1.1 must be between 0 and 1",
		);

		const invalidRss = runs.map((run) =>
			run.name === "peak-rss-mib" ? benchmarkRun(run.name, 0) : run,
		);
		expect(validateBenchmarkRuns(invalidRss)).toContain(
			"peak-rss-mib: sample 0 must be greater than 0",
		);
	});

	test("does not let an invalid current run pass baseline comparison", () => {
		const run = benchmarkRun("peak-rss-mib", 0);
		const baseline = approvedBaseline({
			thresholds: {
				"peak-rss-mib": {
					direction: "lower-is-better",
					approved: sampleSummary([50]),
					unit: "MiB",
				},
			},
		});

		expect(compareAgainstBaseline(run, baseline)).toContain(
			"peak-rss-mib: sample 0 must be greater than 0",
		);
	});

	test("recomputes approved summaries from their raw samples before comparison", () => {
		const baseline = approvedBaseline({
			thresholds: {
				"handshake-p50-ms": {
					direction: "lower-is-better",
					approved: {
						...sampleSummary([10, 11, 12]),
						mean: 0,
						min: 0,
						max: 0,
						stddev: 0,
						ci95Low: 0,
						ci95High: 0,
					},
					unit: "ms",
				},
			},
		});

		expect(
			compareAgainstBaseline(benchmarkRun("handshake-p50-ms", 11), baseline),
		).toBeNull();
	});

	test("requires an exact candidate, machine, toolchain, approver, and capture artifact", () => {
		const commit = "a".repeat(40);
		const tempRoot = mkdtempSync(resolve(tmpdir(), "wt-bench-base-"));
		TEMP_ROOTS.push(tempRoot);
		const artifactPath = resolve(tempRoot, "capture.json");
		const artifactBody = JSON.stringify({ commit, runs: [] });
		writeFileSync(artifactPath, artifactBody);
		const artifactSha256 = createHash("sha256")
			.update(artifactBody)
			.digest("hex");
		const baseline = approvedBaseline({
			commit,
			artifactPath,
			artifactSha256,
		});
		const current = {
			commit,
			machine: "darwin/arm64/local/runner-a",
			bunVersion: "1.3.14",
			rustcVersion: "rustc 1.100.1",
		};
		expect(validateApprovedBaselineContext(baseline, current)).toEqual([]);
		expect(toolchainHash(current.bunVersion, current.rustcVersion)).toBe(
			createHash("sha256").update("1.3.14\nrustc 1.100.1").digest("hex"),
		);

		expect(
			validateApprovedBaselineContext(baseline, {
				...current,
				commit: "b".repeat(40),
			}),
		).toContain(
			"approved baseline commit does not exactly match candidate commit",
		);
		expect(
			validateApprovedBaselineContext(
				approvedBaseline({
					commit: "deadbeef",
					artifactPath,
					artifactSha256,
				}),
				current,
			),
		).toContain("approved baseline commit is not a full Git SHA");
		expect(
			validateApprovedBaselineContext(
				approvedBaseline({
					commit,
					artifactPath,
					artifactSha256,
					approver: "",
				}),
				current,
			),
		).toContain("approved baseline requires an explicit approver");
		expect(
			validateApprovedBaselineContext(baseline, {
				...current,
				machine: "linux/x64/github-actions/runner-b",
			}),
		).toContain("approved baseline machine does not match candidate machine");
		expect(
			validateApprovedBaselineContext(baseline, {
				...current,
				bunVersion: "1.3.15",
			}),
		).toContain(
			"approved baseline Bun runtime does not match candidate runtime",
		);
		expect(
			validateApprovedBaselineContext(baseline, {
				...current,
				rustcVersion: "rustc 1.96.0",
			}),
		).toContain(
			"approved baseline Rust runtime does not match candidate runtime",
		);
	});

	test("rejects dirty and locally unbound measurements before trusting evidence", () => {
		expect(
			benchmarkBindingFailures({
				commit: "a".repeat(40),
				machine: "darwin/arm64/local/runner-a",
				bunVersion: "1.3.14",
				rustcVersion: "rustc 1.100.1",
				dirtyWorkingTree: true,
				explicitMachineBinding: true,
				ciBoundRun: false,
			}),
		).toContain(
			"benchmark evidence is unbound because the git worktree is dirty",
		);

		expect(
			benchmarkBindingFailures({
				commit: "a".repeat(40),
				machine: "darwin/arm64/local/runner-a",
				bunVersion: "1.3.14",
				rustcVersion: "rustc 1.100.1",
				dirtyWorkingTree: false,
				explicitMachineBinding: false,
				ciBoundRun: false,
			}),
		).toContain(
			"benchmark evidence is unbound because BENCH_MACHINE_IDENTITY is required outside CI",
		);
	});

	test("kills descendant-held benchmark pipes with bounded timeouts", async () => {
		const tempRoot = mkdtempSync(resolve(tmpdir(), "wt-bench-lib-"));
		TEMP_ROOTS.push(tempRoot);
		const fixturePath = resolve(tempRoot, "held-pipe-fixture.mjs");
		writeFileSync(
			fixturePath,
			`
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";

if (process.argv[2] === "grandchild") {
	process.stdout.write("grandchild stdout\\n");
	process.stderr.write("grandchild stderr\\n");
	// A broken reaper must never leak an immortal process from a failing test.
    setTimeout(() => process.exit(0), 8000);
} else {
	const grandchild = spawn(process.execPath, [process.argv[1], "grandchild"], {
		detached: false,
		stdio: "inherit",
	});
	writeFileSync(process.env.PID_FILE, String(grandchild.pid));
    grandchild.unref();
    // Windows taskkill /T needs a live parent to traverse the tree.
    if (process.platform === "win32") setTimeout(() => process.exit(0), 8000);
	process.stdout.write("bench parent stdout\\n");
	process.stderr.write("bench parent stderr\\n");
}
`,
			"utf8",
		);

		await expect(
			runCommand(
				[process.execPath, fixturePath],
				{ PID_FILE: resolve(tempRoot, "holder.pid") },
				{ outerTimeoutMs: 1500, terminateGraceMs: 150, drainTimeoutMs: 150 },
			),
		).rejects.toThrow(/timed out/);
		const pid = Number(readFileSync(resolve(tempRoot, "holder.pid"), "utf8"));
		if (!Number.isSafeInteger(pid) || pid <= 0)
			throw new Error("Missing grandchild PID");
		const alive = () => {
			try {
				process.kill(pid, 0);
				return true;
			} catch (err) {
				if ((err as NodeJS.ErrnoException).code === "ESRCH") return false;
				throw err;
			}
		};
		for (let retry = 0; retry < 40 && alive(); retry++) await Bun.sleep(25);
		expect(alive(), "inherited-pipe holder survived termination").toBe(false);
	});
});

function coverageJob(workflow: string) {
	return (
		Bun.YAML.parse(workflow) as {
			jobs: {
				coverage: {
					permissions: Record<string, string>;
					"timeout-minutes": number | string;
					steps: { name?: string; uses?: string; run?: string }[];
				};
			};
		}
	).jobs.coverage;
}
describe("Task 14 coverage workflow", () => {
	test("uses Bun's real lcov artifact and only the metrics Bun actually emits", () => {
		const workflow = readFileSync(
			resolve(ROOT, ".github/workflows/coverage.yml"),
			"utf8",
		);

		const steps = coverageJob(workflow).steps;
		const checks =
			steps.find((step) => step.name === "Enforce risk-module coverage floors")
				?.run ?? "";
		expect(checks).toContain(
			'check_json_report("coverage/native-coverage.json", native_floors)',
		);
		expect(checks).toContain(
			'check_json_report("coverage/wasm-coverage.json", wasm_floors)',
		);
		expect(checks).toContain(
			'check_lcov_report("coverage/bun/lcov.info", bun_floors)',
		);
		const commands = steps
			.map((step) => step.run ?? "")
			.filter(
				(run) => run.startsWith("cargo llvm-cov ") && run.includes("--json"),
			);
		expect(commands).toHaveLength(2);
		for (const command of commands)
			expect(command.split(/\s+/)).toContain("--branch");
		expect(
			steps.some((step) =>
				step.run?.includes("cp coverage/lcov.info coverage/bun/lcov.info"),
			),
		).toBe(true);
		expect(workflow).not.toContain("coverage/bun.lcov");
		expect(workflow).toContain("function_floor");
		expect(workflow).toContain('line.startswith("FNF:")');
		expect(workflow).toContain('line.startswith("FNH:")');
		expect(workflow).not.toContain('line.startswith("FNDA:")');
		expect(workflow).not.toContain('line.startswith("BRDA:")');
		expect(workflow).toContain("function coverage");
	});

	test("pins dependencies and bounds workflow execution", () => {
		const workflow = readFileSync(
			resolve(ROOT, ".github/workflows/coverage.yml"),
			"utf8",
		);

		const job = coverageJob(workflow);
		expect(job.permissions).toEqual({ contents: "read" });
		expect(job["timeout-minutes"]).toBe(
			"${{ github.event_name == 'pull_request' && 10 || 45 }}",
		);
		expect(
			job.steps.some((step) =>
				step.run?.includes(
					"cargo install cargo-llvm-cov --version 0.8.7 --locked",
				),
			),
		).toBe(true);
		for (const step of job.steps)
			if (step.uses) expect(step.uses).toMatch(/@[a-f0-9]{40}$/);
	});
});

describe("Task 14 benchmark gate contract", () => {
	test("keeps benchmark baselines explicitly blocked until an approved measured capture exists", () => {
		const baseline = readFileSync(
			resolve(ROOT, "tools/bench/approved-baselines.json"),
			"utf8",
		);
		const doc = readFileSync(
			resolve(ROOT, "docs/BENCHMARK_BASELINES.md"),
			"utf8",
		);
		const releaseWorkflow = readFileSync(
			resolve(ROOT, ".github/workflows/release.yml"),
			"utf8",
		);

		const recorded = JSON.parse(baseline) as ApprovedBaselines;
		expect(recorded.status).toBe("blocked");
		expect(recorded.thresholds).toEqual({});
		expect(baselineArtifactStatusMessage(recorded, "baseline.json")).toBe(
			"No approved benchmark comparison is available in baseline.json (status blocked).",
		);
		expect(
			baselineArtifactStatusMessage({ ...recorded, status: "approved" }),
		).toBeNull();
		expect(doc).toContain("do not populate thresholds by hand");
		const bench = (
			Bun.YAML.parse(releaseWorkflow) as {
				jobs: Record<string, { steps: Record<string, unknown>[] }>;
			}
		).jobs["bench-regress"];
		expect(
			bench?.steps.find((step) => step.run === "bun run bench:regress"),
		).toMatchObject({ "continue-on-error": true });
	});

	test("removes the standalone handshake p95 threshold from regression mode", () => {
		const source = readFileSync(
			resolve(ROOT, "tools/bench/handshake-latency.ts"),
			"utf8",
		);

		expect(source).not.toContain("BENCH_P95_MAX_MS");
		expect(source).not.toContain("FAIL (p95");
		expect(source).not.toContain("threshold p95<=");
	});

	test("routes baseline capture through the bounded bench command helper", () => {
		const source = readFileSync(
			resolve(ROOT, "tools/bench/baseline.ts"),
			"utf8",
		);
		expect(source).toContain('from "./bench-lib.ts"');
		expect(source).toContain("runCommand(");
		expect(source).not.toContain("new Response(p.stdout).text()");
		expect(source).not.toContain("await p.exited");
	});
});

function benchmarkRun(name: string, value: number): BenchmarkRun {
	const unit =
		name === "datagram-loss-ratio"
			? "ratio"
			: name.includes("throughput")
				? name.includes("stream")
					? "MiB/s"
					: "dgram/s"
				: name === "peak-rss-mib"
					? "MiB"
					: "ms";
	return {
		name,
		unit,
		samples: [value],
		summary: sampleSummary([value]),
		rawOutputs: ["{}"],
	};
}

function requiredRuns(): BenchmarkRun[] {
	return [
		benchmarkRun("handshake-p50-ms", 1),
		benchmarkRun("handshake-p95-ms", 2),
		benchmarkRun("handshake-p99-ms", 3),
		benchmarkRun("close-latency-p99-ms", 1),
		benchmarkRun("stream-throughput-mbps", 1),
		benchmarkRun("datagram-throughput-dgrams-per-sec", 1),
		benchmarkRun("datagram-loss-ratio", 0),
		benchmarkRun("event-loop-delay-p99-ms", 0),
		benchmarkRun("cpu-user-ms", 1),
		benchmarkRun("peak-rss-mib", 1),
	];
}

function approvedBaseline(
	overrides: Partial<ApprovedBaselines> = {},
): ApprovedBaselines {
	const bunVersion = overrides.bunVersion ?? "1.3.14";
	const rustcVersion = overrides.rustcVersion ?? "rustc 1.100.1";
	const commit = overrides.commit ?? "a".repeat(40);
	const artifactPath =
		overrides.artifactPath ?? ".release-evidence/bench/capture.json";
	return {
		status: "approved",
		approvedAt: "2026-07-22T00:00:00.000Z",
		approver: "test-approver",
		commit,
		candidateRelationship: "exact",
		maxAncestryDistance: 32,
		machine: "darwin/arm64/local/runner-a",
		bunVersion,
		rustcVersion,
		toolchainHash: createHash("sha256")
			.update(`${bunVersion}\n${rustcVersion}`)
			.digest("hex"),
		artifactSha256: "c".repeat(64),
		artifactPath,
		minimumDetectableEffect: { relative: 0.1, confidence: 0.95 },
		designWarmups: 3,
		designRounds: 15,
		notes: [],
		thresholds: {},
		...overrides,
	};
}

describe("Task 14 scale proof contract", () => {
	test("requires an observed diverse live set and complete recovery evidence", () => {
		const source = readFileSync(
			resolve(ROOT, "tools/load/distributed-scale.ts"),
			"utf8",
		);
		for (const field of [
			"peakLiveSessions",
			"sourceIdentityCount",
			"liveSetHeldMs",
			"admissionShedCount",
			"finalGauges",
			"closeDurationMs",
		]) {
			expect(source).toContain(field);
		}
	});

	test("retains mandatory RSS budgets and explicit TLS credentials", () => {
		const source = readFileSync(
			resolve(ROOT, "tools/load/distributed-scale.ts"),
			"utf8",
		);
		expect(source).not.toContain("requireRssBudget: boolean");
		expect(source).not.toContain('tls: { certPem: "", keyPem: "" }');
	});
});

test("stream benchmark receives a fast echo before the write callback", async () => {
	const readers: number[] = [];
	const stream = new Duplex({
		read() {},
		write(chunk, _encoding, done) {
			readers.push(this.listenerCount("data"));
			this.push(chunk);
			setImmediate(done);
		},
	});
	try {
		for (let i = 0; i < 2; i++) await echoRound(stream, Buffer.from("echo"));
		expect(readers).toEqual([1, 1]);
		expect(stream.listenerCount("data")).toBe(0);
		expect(stream.listenerCount("error")).toBe(0);
	} finally {
		stream.destroy();
	}
}, 2000);
