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
) {
	if (
		result.exitCode !== 0 ||
		result.exitSignal !== null ||
		result.timedOut ||
		result.forceKilled ||
		result.stdoutDrainTimedOut ||
		result.stderrDrainTimedOut
	)
		throw Error("incomplete overload client: " + JSON.stringify(result));
	const admitted = Math.min(cap, attempts),
		denied = attempts - admitted;
	const refused =
		target === "addon"
			? "connection closed by peer: E_LIMIT_EXCEEDED (code 3992)"
			: "server rejected WebTransport session request";
	const errors = result.stderr
		.split(/\r?\n/)
		.filter(Boolean)
		.filter((line) => !/^load-client: (arrival=|mode=)/.test(line));
	if (
		errors.length !== denied ||
		errors.some(
			(line) => line !== "load-client: session connect failed: " + refused,
		)
	)
		throw Error("unexpected refusal evidence " + errors);
	const lines = result.stdout.split(/\r?\n/).filter(Boolean);
	function unique(prefix: string) {
		const matching = lines.filter((x) =>
			x.startsWith("load-client: " + prefix),
		);
		if (matching.length !== 1) throw Error("missing or duplicate " + prefix);
		return matching[0]!.slice(("load-client: " + prefix).length);
	}
	if (
		unique("sessions ") !== "ok=" + admitted + " err=" + denied ||
		unique("PASS") !== "" ||
		lines.some((x) => x.includes("FAIL"))
	)
		throw Error("invalid client outcome");
	const summary = JSON.parse(unique("summary "));
	const probes = [
		"datagram-echo",
		"uni-echo",
		"bidi-echo",
		"stream-reset",
		"stop-sending",
	];
	if (
		summary.mode !== "load" ||
		probes.some((k) => summary.observedOperationCounts?.[k] !== admitted)
	)
		throw Error("incomplete probes");
	const sent = Number(/^(\d+) err=0$/.exec(unique("datagrams sent="))?.[1]);
	const opened = Number(/^(\d+) err=0$/.exec(unique("streams opened="))?.[1]);
	const load = Number(unique("load streams opened="));
	const received = Number(
		/^(\d+) bytes tx=\d+ rx=\d+$/.exec(unique("datagrams received="))?.[1],
	);
	if (
		![sent, opened, load, received].every(Number.isSafeInteger) ||
		sent <= admitted ||
		load < admitted ||
		opened !== load + 4 * admitted ||
		received < admitted ||
		received > sent - admitted ||
		received !== summary.datagramsReceived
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
			throw Error(
				"overload " + key + " expected " + value + " observed " + m[key],
			);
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
				process.cwd() + "/target/debug/load-client",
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
		const client = checkClient(result, target, n);
		await Bun.sleep(target === "addon" ? 8000 : 3000);
		const server = checkDrain(await snapshot(), target, attempts, canary);
		console.log(JSON.stringify({ target, canary, client, server }));
	}
}
