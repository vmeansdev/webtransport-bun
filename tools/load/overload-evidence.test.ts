import { expect, test } from "bun:test";
import { checkClient, checkDrain } from "./overload-evidence.ts";

const summary = {
	mode: "load",
	observedOperationCounts: {
		"datagram-echo": 1,
		"uni-echo": 1,
		"bidi-echo": 1,
		"stream-reset": 1,
		"stop-sending": 1,
	},
	datagramsReceived: 20,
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
	stdout: `load-client: summary ${JSON.stringify(summary)}
load-client: sessions ok=1 err=0
load-client: datagrams sent=21 err=0
load-client: datagrams received=20 bytes tx=0 rx=312
load-client: streams opened=6 err=0
load-client: load streams opened=2
load-client: PASS`,
};
test("overload refuses a crashed client despite passing traffic counters", () => {
	expect(checkClient(valid, "addon", 1).received).toBe(20);
	expect(
		() => checkClient({ ...valid, exitCode: 101 }, "addon", 1),
		"crash cannot certify overload",
	).toThrow("incomplete overload client");
	for (const change of [
		{ exitSignal: "SIGTERM" },
		{ timedOut: true },
		{ forceKilled: true },
		{ stdoutDrainTimedOut: true },
		{ stderrDrainTimedOut: true },
		{ stderr: "thread panicked" },
		{ stdout: valid.stdout + "\n" + valid.stdout },
		{ stdout: valid.stdout.replace("sent=21", "sent=1") },
		{ stdout: valid.stdout.replace("opened=2", "opened=0") },
		{ stdout: valid.stdout.replace('"stream-reset":1', '"stream-reset":0') },
	]) {
		expect(() => checkClient({ ...valid, ...change }, "addon", 1)).toThrow();
	}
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
