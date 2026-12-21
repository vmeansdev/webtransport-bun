import { expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkSinkGate, sinkParameters } from "./check-sink-gate.ts";

const root = join(import.meta.dir, "..");
const workflow = Bun.YAML.parse(
	readFileSync(join(root, ".github/workflows/bench-bandwidth.yml"), "utf8"),
) as {
	jobs: {
		bench: {
			steps: {
				name?: string;
				id?: string;
				run?: string;
				env?: Record<string, string>;
			}[];
		};
	};
};
function step(name: string) {
	const current = workflow.jobs.bench.steps.find((item) => item.name === name);
	if (!current?.run) throw new Error("missing " + name);
	return current;
}
function cell(saturatePct: number) {
	const row = {
		streams: 8,
		rateHz: 100,
		payloadBytes: 1024,
		durationS: 30,
		wakeTimeoutMs: 0.5,
		saturatePct,
		samples: 1000,
	};
	return [
		{ ...row, mode: "facade", latencyMs: { p50: 1, p90: 5, p99: 11, max: 20 } },
		{ ...row, mode: "sink", latencyMs: { p50: 0.5, p90: 1, p99: 5, max: 7 } },
	] as const;
}

test("R5E31 requires paired RFC cells at dispatched duty", () => {
	const valid = cell(90);
	const check = (patch: Record<string, unknown>) =>
		checkSinkGate(cell(0), [valid[0], { ...valid[1], ...patch }], 90);
	expect(check({})).toHaveLength(4);
	expect(() => checkSinkGate([], valid, 90)).toThrow("expected two rows");
	expect(() => checkSinkGate(cell(0), [...valid, valid[1]], 90)).toThrow(
		"expected two rows",
	);
	expect(() => checkSinkGate(cell(0), [valid[1], valid[1]], 90)).toThrow(
		"one facade and one sink",
	);
	expect(() => checkSinkGate(cell(90), valid, 90)).toThrow("wrong saturation");
	expect(() => check({ saturatePct: 0 })).toThrow("wrong saturation");
	expect(() => check({ saturatePct: 89 })).toThrow("wrong saturation");
	for (const [key, value] of Object.entries({
		streams: 7,
		rateHz: 99,
		payloadBytes: 1023,
		durationS: 29,
		wakeTimeoutMs: 1,
	}))
		expect(() => check({ [key]: value }), key).toThrow(
			"wrong sink benchmark workload",
		);
	for (const samples of [
		999,
		1000.5,
		undefined,
		Number.NaN,
		Number.MAX_SAFE_INTEGER + 1,
		"1000",
	])
		expect(() => check({ samples })).toThrow("invalid sample count");
	for (const key of ["p50", "p90", "p99", "max"]) {
		for (const value of [-1, undefined, "2", Infinity])
			expect(() =>
				check({ latencyMs: { ...valid[1].latencyMs, [key]: value } }),
			).toThrow("invalid sink benchmark latency");
	}
	for (const change of [{ p50: 2 }, { p90: 6 }, { max: 4 }]) {
		expect(() =>
			check({ latencyMs: { ...valid[1].latencyMs, ...change } }),
		).toThrow("unordered latency quantiles");
	}
	expect(() =>
		check({ latencyMs: { ...valid[1].latencyMs, p99: 5.0001 } }),
	).toThrow("exceeds the 5ms envelope");
});

test("R5E31 validates typed dispatch parameters", () => {
	expect(sinkParameters("{}")).toEqual({
		saturatePct: 90,
		soakSeconds: 0,
		runnerLabel: "heavy",
	});
	expect(
		sinkParameters(
			'{"saturatePct":100,"soakSeconds":86400,"runnerLabel":"soak"}',
		),
	).toEqual({ saturatePct: 100, soakSeconds: 86400, runnerLabel: "soak" });
	expect(sinkParameters('{"saturatePct":1}').saturatePct).toBe(1);
	expect(() => sinkParameters("[]")).toThrow("must be a JSON object");
	expect(() => sinkParameters('{"typo":1}')).toThrow("unknown sink_params key");
	expect(() => sinkParameters('{"runnerLabel":"other"}')).toThrow(
		"invalid runnerLabel",
	);
	for (const saturatePct of [0, 101, 1.1, null, true, "90"]) {
		expect(() => sinkParameters(JSON.stringify({ saturatePct }))).toThrow(
			"invalid saturatePct",
		);
	}
	for (const soakSeconds of [-1, 1.1, "0", false, null]) {
		expect(() => sinkParameters(JSON.stringify({ soakSeconds }))).toThrow(
			"invalid soakSeconds",
		);
	}
});

test("R5E31 runs candidate check against exact SHA and forbids fallback refs", () => {
	const run = step("Verify benchmark candidate").run;
	const head = "a".repeat(40);
	const check = (candidate: string, probe = "false") =>
		Bun.spawnSync(
			["bash", "-c", `git(){ printf '%s\\n' "${head}"; }\n${run}`],
			{
				env: { ...process.env, CANDIDATE: candidate, PROBE_ONLY: probe },
				timeout: 5000,
			},
		).exitCode;
	expect(check(head)).toBe(0);
	expect(check(head, "true")).toBe(0);
	expect(check("b".repeat(40)), "candidate mismatch").toBe(2);
	expect(check("development")).toBe(2);
	expect(check(head, "maybe"), "bad probe flag").toBe(2);
});

test("R5E31 workflow passes verified duty to both execution and grading", () => {
	const validation = step("Validate benchmark mode");
	const gate = step("Sink latency gate");
	expect(gate.env?.SINK_SAT).toBe(
		"$" + "{{ steps." + validation.id + ".outputs.saturation }}",
	);
	const dir = mkdtempSync(join(tmpdir(), "sink-gate-"));
	try {
		const output = join(dir, "outputs");
		const run = Bun.spawnSync(["bash", "-c", validation.run ?? ""], {
			cwd: root,
			env: {
				...process.env,
				GITHUB_OUTPUT: output,
				MODE: "sink-gate",
				SINK_PARAMS: '{"saturatePct":82}',
			},
			timeout: 5000,
		});
		expect(run.exitCode, run.stderr.toString()).toBe(0);
		expect(readFileSync(output, "utf8")).toBe("saturation=82\n");
		const idle = join(dir, "idle.json");
		const sat = join(dir, "sat.json");
		writeFileSync(idle, JSON.stringify(cell(0)));
		writeFileSync(sat, JSON.stringify(cell(82)));
		const grade = () =>
			Bun.spawnSync(
				[process.execPath, join(root, "scripts/check-sink-gate.ts")],
				{
					env: {
						...process.env,
						SINK_SAT: "82",
						IDLE_JSON: idle,
						SAT_JSON: sat,
					},
					timeout: 5000,
				},
			);
		const ok = grade();
		expect(ok.exitCode).toBe(0);
		expect(ok.stdout.toString()).toContain("check-sink-gate: PASS");
		writeFileSync(
			sat,
			JSON.stringify([
				{
					mode: "sink",
					saturatePct: 0,
					latencyMs: { p50: 0, p90: 0, p99: -1, max: 0 },
				},
			]),
		);
		const rejected = grade();
		expect(rejected.exitCode, "malformed cell failed").toBe(1);
		expect(rejected.stderr.toString()).toContain("expected two rows");
		expect(rejected.stdout.toString()).not.toContain("PASS");
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
});
