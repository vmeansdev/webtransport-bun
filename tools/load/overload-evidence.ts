import {
	type BoundedCommandResult,
	runCommandWithBoundedOutput,
} from "./distributed-scale.ts";

export type Target = "reference" | "addon";
const cap = 5;
export function checkClient(
	result: BoundedCommandResult,
	target: Target,
	attempts: number,
	url: string,
	seconds: number,
) {
	if (
		result.exitCode !== 0 ||
		result.exitSignal !== null ||
		result.timedOut ||
		result.forceKilled ||
		result.stdoutDrainTimedOut ||
		result.stderrDrainTimedOut
	)
		throw Error(`incomplete overload client: ${JSON.stringify(result)}`);
	const admitted = Math.min(cap, attempts),
		denied = attempts - admitted;
	const refused =
		target === "addon"
			? "connection closed by peer: E_LIMIT_EXCEEDED (code 3992)"
			: "server rejected WebTransport session request";
	// Only the two refusal diagnostics are allowed on stderr. In particular,
	// neither a panic nor a second copy of the metadata is a refusal.
	function records(text: string) {
		return text === "" ? [] : text.replace(/\r?\n$/, "").split(/\r?\n/);
	}
	const errors = records(result.stderr);
	if (
		errors.length !== denied ||
		errors.some(
			(line) => line !== `load-client: session connect failed: ${refused}`,
		)
	)
		throw Error(`unexpected refusal evidence ${errors}`);
	const lines = records(result.stdout);
	if (
		lines.length !== 11 ||
		lines[0] !==
			"load-client: arrival=uniform tick_hz=64 latency_stamp=false" ||
		lines[1] !==
			`load-client: mode=load url=${url} sessions=${attempts} duration=${seconds}s datagrams/s=10 streams/s=1 payload_bytes=0 hold_ms=1000 skip_probes=false budgets(session=${denied}, datagram=0, stream=0)` ||
		lines[3] !== `load-client: sessions ok=${admitted} err=${denied}` ||
		lines[10] !== "load-client: PASS"
	)
		throw Error("invalid overload client transcript");
	function counters(index: number, pattern: RegExp) {
		const match = pattern.exec(lines[index] ?? "");
		if (!match) throw Error(`invalid overload counters at line ${index + 1}`);
		const values = match.slice(1).map((text) => {
			const n = Number(text);
			if (!Number.isSafeInteger(n) || String(n) !== text)
				throw Error(`invalid overload integer ${text}`);
			return n;
		});
		return (field = 0) => {
			const n = values[field];
			if (n === undefined) throw Error("missing overload counter");
			return n;
		};
	}
	const skipped = counters(4, /^load-client: skipped ticks=(\d+)$/)();
	// The fixed 10 Hz + 1 stream/s shape uses the independent clock.
	const clock = counters(
		5,
		/^load-client: clock expired=(\d+) late=(\d+) maxLagNs=(\d+) maxSubmitNs=(\d+)$/,
	);
	const late = clock(1) > 0;
	const fullPeriodElapsed = clock(2) >= 100_000_000;
	if (clock(0) > skipped || late !== fullPeriodElapsed)
		throw Error("unexpected overload deadline clock");
	const sent = counters(6, /^load-client: datagrams sent=(\d+) err=0$/)();
	const traffic = counters(
		7,
		/^load-client: datagrams received=(\d+) bytes tx=0 rx=(\d+)$/,
	);
	const received = traffic(),
		rx = traffic(1);
	const opened = counters(8, /^load-client: streams opened=(\d+) err=0$/)();
	const load = counters(9, /^load-client: load streams opened=(\d+)$/)();
	const probes = [
		"datagram-echo",
		"uni-echo",
		"bidi-echo",
		"stream-reset",
		"stop-sending",
	];
	// Match the complete canonical record from load_summary_json, including
	// class order and all byte counters. JSON.parse would lose duplicate keys.
	const summary = JSON.stringify({
		mode: "load",
		requiredOperationClasses: probes,
		observedOperationCounts: Object.fromEntries(
			probes.map((key) => [key, admitted]),
		),
		observedReconnects: 0,
		datagramsReceived: received,
		datagramBytesSent: 0,
		datagramBytesReceived: rx,
	});
	if (lines[2] !== `load-client: summary ${summary}`)
		throw Error("inconsistent overload summary");
	// payload_bytes=0 counts zero configured tx bytes but actually echoes
	// "load:datagram:" followed by the decimal digits of a u64.
	if (
		sent <= admitted ||
		load < admitted ||
		opened !== load + 4 * admitted ||
		received < admitted ||
		received > sent - admitted ||
		rx < 15 * received ||
		rx > 34 * received
	)
		throw Error("missing workload progress or operation errors");
	return { admitted, denied, sent, opened, load, received };
}

export function checkDrain(
	raw: unknown,
	target: Target,
	attempts: number,
	canary: boolean,
) {
	const m = raw as Record<string, unknown>;
	const denied = attempts - cap,
		accepted = canary ? cap + 1 : cap;
	const expected: Record<string, number> = {
		sessionsActive: 0,
		sessionHighWater: cap,
		sessionReservations: accepted,
		sessionCapRefusals: denied,
		limitExceededCount: denied,
		...(target === "reference"
			? { cap, released: accepted }
			: {
					sessionsClosedOther: accepted,
					sessionsClosedByIdle: 0,
					sessionsClosedByReap: 0,
					sessionTasksActive: 0,
					streamTasksActive: 0,
					nativeSessionRegistryEntries: 0,
					rateLimitedCount: 0,
				}),
	};
	for (const [key, value] of Object.entries(expected))
		if (m[key] !== value)
			throw Error(`overload ${key} expected ${value} observed ${m[key]}`);
	return expected;
}
export async function exerciseOverload(
	target: Target,
	url: string,
	attempts: number,
	duration: number,
	snapshot: () => Promise<unknown>,
) {
	for (const canary of [false, true]) {
		const n = canary ? 1 : attempts,
			seconds = canary ? 2 : duration;
		const result = await runCommandWithBoundedOutput(
			[
				`${process.cwd()}/target/debug/load-client`,
				"--url",
				url,
				"--sessions",
				String(n),
				"--duration",
				String(seconds),
				"--datagrams-per-sec",
				"10",
				"--streams-per-sec",
				"1",
				"--max-session-errors",
				String(Math.max(0, n - cap)),
			],
			{ outerTimeoutMs: (seconds + 20) * 1000 },
		);
		const client = checkClient(result, target, n, url, seconds);
		await Bun.sleep(target === "addon" ? 8000 : 3000);
		const server = checkDrain(await snapshot(), target, attempts, canary);
		console.log(JSON.stringify({ target, canary, client, server }));
	}
}
