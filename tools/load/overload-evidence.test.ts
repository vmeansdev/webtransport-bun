import { expect, test } from "bun:test";
import { checkClient, checkDrain } from "./overload-evidence.ts";

const url = "https://127.0.0.1:4141";
const summary = {
	mode: "load",
	requiredOperationClasses: [
		"datagram-echo",
		"uni-echo",
		"bidi-echo",
		"stream-reset",
		"stop-sending",
	],
	observedOperationCounts: {
		"datagram-echo": 1,
		"uni-echo": 1,
		"bidi-echo": 1,
		"stream-reset": 1,
		"stop-sending": 1,
	},
	observedReconnects: 0,
	datagramsReceived: 20,
	datagramBytesSent: 0,
	datagramBytesReceived: 312,
};
const valid = {
	exitCode: 0,
	exitSignal: null,
	timedOut: false,
	forceKilled: false,
	durationMs: 2000,
	stdoutDrainTimedOut: false,
	stderrDrainTimedOut: false,
	stderr: "",
	stdout: `load-client: arrival=uniform tick_hz=64 latency_stamp=false
load-client: mode=load url=${url} sessions=1 duration=2s datagrams/s=10 streams/s=1 payload_bytes=0 hold_ms=1000 skip_probes=false budgets(session=0, datagram=0, stream=0)
load-client: summary ${JSON.stringify(summary)}
load-client: sessions ok=1 err=0
load-client: skipped ticks=0
load-client: clock expired=0 late=0 maxLagNs=0 maxSubmitNs=0
load-client: datagrams sent=21 err=0
load-client: datagrams received=20 bytes tx=0 rx=312
load-client: streams opened=6 err=0
load-client: load streams opened=2
load-client: PASS`,
};
test("overload refuses a crashed client despite passing traffic counters", () => {
	expect(checkClient(valid, "addon", 1, url, 2).received).toBe(20);
	expect(
		() => checkClient({ ...valid, exitCode: 101 }, "addon", 1, url, 2),
		"crash cannot certify overload",
	).toThrow("incomplete overload client");
	for (const change of [
		{ exitSignal: "SIGTERM" },
		{ timedOut: true },
		{ forceKilled: true },
		{ stdoutDrainTimedOut: true },
		{ stderrDrainTimedOut: true },
		{ stderr: "thread panicked" },
		{ stdout: `${valid.stdout}\n${valid.stdout}` },
		{ stdout: valid.stdout.replace("sent=21", "sent=1") },
		{ stdout: valid.stdout.replace("opened=2", "opened=0") },
		{ stdout: valid.stdout.replace('"stream-reset":1', '"stream-reset":0') },
	]) {
		expect(() =>
			checkClient({ ...valid, ...change }, "addon", 1, url, 2),
		).toThrow();
	}
});
test("overload validates the entire emitted transcript", () => {
	const verify = (stdout: string, stderr = "") =>
		checkClient({ ...valid, stdout, stderr }, "addon", 1, url, 2);
	const active = valid.stdout.replace(
		"maxLagNs=0 maxSubmitNs=0",
		"maxLagNs=51880 maxSubmitNs=10442",
	);
	expect(verify(active).received).toBe(20);
	expect(
		() => verify(active.replace("expired=0", "expired=1")),
		"expiry exceeds skipped ticks",
	).toThrow("unexpected overload deadline clock");
	expect(
		() => verify(active.replace("late=0", "late=1")),
		"early slot reported late",
	).toThrow("unexpected overload deadline clock");
	expect(
		verify(active.replace("late=0 maxLagNs=51880", "late=1 maxLagNs=100000000"))
			.received,
	).toBe(20);
	expect(verify(`${valid.stdout.replaceAll("\n", "\r\n")}\r\n`).received).toBe(
		20,
	);
	expect(
		() => verify(`${valid.stdout}\nthread panicked`),
		"unexpected stdout cannot certify overload",
	).toThrow("invalid overload client transcript");
	expect(
		() => verify(valid.stdout, "load-client: arrival=uniform thread panicked"),
		"metadata cannot hide stderr",
	).toThrow("unexpected refusal evidence");
	expect(
		() =>
			verify(
				valid.stdout
					.replace("rx=312", "rx=0")
					.replace('"datagramBytesReceived":312', '"datagramBytesReceived":0'),
			),
		"zero-byte echoes cannot certify overload",
	).toThrow("missing workload progress");
	expect(
		() =>
			verify(
				valid.stdout
					.replace("rx=312", "rx=681")
					.replace(
						'"datagramBytesReceived":312',
						'"datagramBytesReceived":681',
					),
			),
		"oversized echoes cannot certify overload",
	).toThrow("missing workload progress");
	expect(
		() =>
			verify(
				valid.stdout.replace(
					'"datagramBytesReceived":312',
					'"datagramBytesReceived":313',
				),
			),
		"summary bytes must match receipt",
	).toThrow("inconsistent overload summary");
	expect(
		() =>
			verify(
				valid.stdout.replace(
					"load streams opened=2",
					"load streams opened=2e0",
				),
			),
		"exponent is not a counter",
	).toThrow("invalid overload counters");
	for (const [from, to] of [
		[url, "https://wrong.test"],
		["sessions=1", "sessions=2"],
		["duration=2s", "duration=1s"],
		["session=0", "session=1"],
		["tick_hz=64", "tick_hz=63"],
		["clock expired=0", "clock expired=0 thread panicked"],
		["skipped ticks=0", "skipped ticks=01"],
		["maxLagNs=0", "maxLagNs=100000000"],
		["skipped ticks=0", "skipped ticks=9007199254740992"],
		['"observedReconnects":0', '"observedReconnects":1,"observedReconnects":0'],
		['"datagram-echo",', ""],
		["tx=0", "tx=1"],
		["PASS", "PASS\nload-client: mode=load"],
	] as const) {
		expect(() => verify(valid.stdout.replace(from, to)), from).toThrow();
	}
});
test("overload requires exactly the expected target-specific refusals", () => {
	const full = {
		...summary,
		observedOperationCounts: {
			"datagram-echo": 5,
			"uni-echo": 5,
			"bidi-echo": 5,
			"stream-reset": 5,
			"stop-sending": 5,
		},
		datagramsReceived: 250,
		datagramBytesReceived: 4170,
	};
	const reference = {
		...valid,
		stdout: valid.stdout
			.replace("sessions=1 duration=2s", "sessions=10 duration=5s")
			.replace("session=0", "session=5")
			.replace(JSON.stringify(summary), JSON.stringify(full))
			.replace("ok=1 err=0", "ok=5 err=5")
			.replace("sent=21", "sent=255")
			.replace(
				"received=20 bytes tx=0 rx=312",
				"received=250 bytes tx=0 rx=4170",
			)
			.replace("opened=6", "opened=45")
			.replace("opened=2", "opened=25"),
		stderr:
			"load-client: session connect failed: server rejected WebTransport session request\n".repeat(
				5,
			),
	};
	const refusal =
		"load-client: session connect failed: connection closed by peer: E_LIMIT_EXCEEDED (code 3992)\n";
	const addon = {
		...valid,
		stdout: reference.stdout
			.replace("sessions=10 duration=5s", "sessions=20 duration=8s")
			.replace("session=5", "session=15")
			.replace("ok=5 err=5", "ok=5 err=15")
			.replaceAll("250", "400")
			.replaceAll("4170", "6700")
			.replace("sent=255", "sent=405")
			.replace("opened=45", "opened=60")
			.replace("opened=25", "opened=40"),
		stderr: refusal.repeat(15),
	};
	expect(checkClient(reference, "reference", 10, url, 5).denied).toBe(5);
	expect(checkClient(addon, "addon", 20, url, 8).denied).toBe(15);
	expect(
		() =>
			checkClient(
				{ ...reference, stderr: refusal.repeat(5) },
				"reference",
				10,
				url,
				5,
			),
		"wrong reason cannot certify overload",
	).toThrow("unexpected refusal evidence");
	expect(
		() =>
			checkClient(
				{ ...addon, stderr: refusal.repeat(14) },
				"addon",
				20,
				url,
				8,
			),
		"missing refusal cannot certify overload",
	).toThrow("unexpected refusal evidence");
});
const flooded = {
	cap: 5,
	sessionsActive: 0,
	sessionHighWater: 5,
	sessionReservations: 5,
	sessionCapRefusals: 5,
	limitExceededCount: 5,
	released: 5,
};
test("a drained server cannot conceal transient excess admissions", () => {
	expect(checkDrain(flooded, "reference", 10, false).released).toBe(5);
	expect(
		() =>
			checkDrain({ ...flooded, sessionHighWater: 6 }, "reference", 10, false),
		"transient excess must fail",
	).toThrow("sessionHighWater");
	for (const change of [
		{ sessionCapRefusals: 0 },
		{ limitExceededCount: 6 },
		{ released: 4 },
		{ sessionsActive: 1 },
		{ sessionReservations: 6 },
		{ cap: 6 },
	]) {
		expect(() =>
			checkDrain({ ...flooded, ...change }, "reference", 10, false),
		).toThrow();
	}
	expect(() => checkDrain(flooded, "reference", 10, true)).toThrow(
		"sessionReservations",
	);
	expect(
		checkDrain(
			{ ...flooded, sessionReservations: 6, released: 6 },
			"reference",
			10,
			true,
		).released,
	).toBe(6);
});
