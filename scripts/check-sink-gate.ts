/** Validate the paired RFC_STREAM_SINK §9.4 benchmark. The facade is a
 * comparison arm and has no latency ceiling. */
import { appendFileSync } from "node:fs";

function integer(
	value: unknown,
	minimum: number,
	maximum: number,
	label: string,
): number {
	if (
		typeof value !== "number" ||
		!Number.isSafeInteger(value) ||
		value < minimum ||
		value > maximum
	)
		throw new Error(`invalid ${label}`);
	return value;
}

export function sinkParameters(raw: string) {
	const params = JSON.parse(raw || "{}");
	if (!params || typeof params !== "object" || Array.isArray(params))
		throw new Error("sink_params must be a JSON object");
	for (const key of Object.keys(params))
		if (!["saturatePct", "soakSeconds", "runnerLabel"].includes(key))
			throw new Error("unknown sink_params key");
	const { saturatePct = 90, soakSeconds = 0, runnerLabel = "heavy" } = params;
	if (runnerLabel !== "heavy" && runnerLabel !== "soak")
		throw new Error("invalid runnerLabel");
	return {
		saturatePct: integer(saturatePct, 1, 100, "saturatePct"),
		soakSeconds: integer(
			soakSeconds,
			0,
			Number.MAX_SAFE_INTEGER,
			"soakSeconds",
		),
		runnerLabel,
	};
}

function checkCell(rows: unknown, expected: number) {
	if (!Array.isArray(rows) || rows.length !== 2)
		throw new Error("expected two rows per benchmark cell");
	const pair = new Map<string, number>();
	const lines: string[] = [];
	for (const row of rows) {
		if (!row || !["facade", "sink"].includes(row.mode) || pair.has(row.mode))
			throw new Error("expected one facade and one sink row");
		if (row.saturatePct !== expected) throw new Error("wrong saturation");
		if (
			row.streams !== 8 ||
			row.rateHz !== 100 ||
			row.payloadBytes !== 1024 ||
			row.durationS !== 30 ||
			row.wakeTimeoutMs !== 0.5
		)
			throw new Error("wrong sink benchmark workload");
		integer(row.samples, 1000, Number.MAX_SAFE_INTEGER, "sample count");
		const { p50, p90, p99, max } = row.latencyMs ?? {};
		if (
			![p50, p90, p99, max].every(
				(value) => Number.isFinite(value) && value >= 0,
			)
		)
			throw new Error("invalid sink benchmark latency");
		if (p50 > p90 || p90 > p99 || p99 > max)
			throw new Error("unordered latency quantiles");
		pair.set(row.mode, p99);
		lines.push(
			`${expected}% ${row.mode}: p50=${p50}ms p90=${p90}ms p99=${p99}ms max=${max}ms samples=${row.samples}`,
		);
	}
	return { lines, sink: pair.get("sink") };
}

export function checkSinkGate(idle: unknown, saturated: unknown, duty: number) {
	integer(duty, 1, 100, "requested saturation");
	const baseline = checkCell(idle, 0);
	const loaded = checkCell(saturated, duty);
	if (loaded.sink === undefined || loaded.sink > 5)
		throw new Error("saturated sink p99 exceeds the 5ms envelope");
	return [...baseline.lines, ...loaded.lines];
}

if (import.meta.main) {
	try {
		if (process.argv[2] === "--dispatch") {
			const { saturatePct } = sinkParameters(process.env.SINK_PARAMS ?? "");
			const output = process.env.GITHUB_OUTPUT;
			if (!output) throw new Error("GITHUB_OUTPUT is required");
			appendFileSync(output, `saturation=${saturatePct}\n`);
		} else {
			const { IDLE_JSON, SAT_JSON, SINK_SAT } = process.env;
			if (!IDLE_JSON || !SAT_JSON || !SINK_SAT)
				throw new Error("IDLE_JSON, SAT_JSON and SINK_SAT are required");
			const rows = checkSinkGate(
				await Bun.file(IDLE_JSON).json(),
				await Bun.file(SAT_JSON).json(),
				Number(SINK_SAT),
			);
			for (const row of rows) console.log(row);
			console.log("check-sink-gate: PASS");
		}
	} catch (error) {
		console.error(
			"check-sink-gate: FAIL",
			error instanceof Error ? error.message : error,
		);
		process.exitCode = 1;
	}
}
