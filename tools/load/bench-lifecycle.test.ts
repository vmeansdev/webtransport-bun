import { expect, test } from "bun:test";
import {
	cleanupBench,
	receiveSink,
	runBenchPair,
	sinkParticipants,
	sinkSamples,
} from "./bench-lifecycle.ts";

function sender(
	exitCode: number | null = 0,
	signalCode: NodeJS.Signals | null = null,
) {
	const pending = Promise.withResolvers<number>();
	if (exitCode !== null) pending.resolve(exitCode);
	return {
		exitCode,
		signalCode,
		exited: pending.promise,
		killed: 0,
		kill() {
			this.killed++;
			pending.resolve(137);
		},
	};
}
const never = new Promise<never>(() => {});
test("bench sink requires ready streams, healthy sender and worker completion", async () => {
	const ready = Promise.resolve();
	const start = async () => [2, 1];
	await expect(
		sinkParticipants(sender(), ready, never, start, 100),
	).resolves.toEqual([2, 1]);
	await expect(
		sinkParticipants(sender(101), ready, never, start, 100),
		"sender crash despite samples",
	).rejects.toThrow("sender exited 101");
	await expect(
		sinkParticipants(sender(0, "SIGTERM"), ready, never, start, 100),
		"sender signal",
	).rejects.toThrow("SIGTERM");
	const delayed = Promise.withResolvers<void>();
	let started = false;
	await expect(
		sinkParticipants(
			sender(),
			delayed.promise,
			never,
			async () => {
				started = true;
				return [1];
			},
			10,
		),
		"missing readiness",
	).rejects.toThrow("sink benchmark timed out");
	delayed.resolve();
	await Promise.resolve();
	expect(started, "no late worker").toBe(false);
	await expect(
		sinkParticipants(sender(), ready, never, () => never, 10),
		"missing worker report",
	).rejects.toThrow("sink benchmark timed out");
	await expect(
		sinkParticipants(
			sender(),
			ready,
			Promise.reject(Error("reader failed")),
			start,
			100,
		),
		"reader failure",
	).rejects.toThrow("reader failed");
	const hung = sender(null);
	await expect(
		sinkParticipants(hung, ready, never, start, 10),
		"missing sender exit",
	).rejects.toThrow("sink benchmark timed out");
	expect(hung.killed, "kill hung sender").toBe(1);
	const unreaped = { ...sender(null), kill() {} };
	await expect(
		runBenchPair(
			unreaped,
			async () => {
				throw Error("worker");
			},
			100,
			"fixture",
			10,
		),
		"bounded sender reap",
	).rejects.toThrow("sender reap timed out");
});
test("bench worker requires complete report and propagates transport errors", async () => {
	function worker() {
		return {
			onmessage: null,
			onmessageerror: null,
			onerror: null,
			postMessage() {},
		} as Parameters<typeof receiveSink>[0];
	}
	function send(data: unknown) {
		const w = worker();
		const result = receiveSink(w, {});
		w.onmessage?.call(w as Worker, new MessageEvent("message", { data }));
		return result;
	}
	await expect(send({ active: 0, latencies: [2] })).resolves.toEqual([2]);
	await expect(
		send({ active: 1, latencies: [2] }),
		"partial ring consumption",
	).rejects.toThrow("incomplete sink worker report");
	await expect(send({ active: 0 }), "missing latency vector").rejects.toThrow(
		"incomplete sink worker report",
	);
	const broken = worker();
	const result = receiveSink(broken, {});
	broken.onerror?.call(broken as Worker, new ErrorEvent("error"));
	await expect(result, "worker crashed").rejects.toThrow("sink worker failed");
	const malformed = worker();
	const message = receiveSink(malformed, {});
	malformed.onmessageerror?.call(
		malformed as Worker,
		new MessageEvent("messageerror"),
	);
	await expect(message, "worker decode failed").rejects.toThrow(
		"sink worker message failure",
	);
});
test("bench sample validation rejects missing or invalid clocks", () => {
	expect(sinkSamples([10, 0, 2])).toEqual([0, 2, 10]);
	expect(() => sinkSamples([]), "empty observations").toThrow(
		"invalid sink latencies",
	);
	expect(() => sinkSamples([1, NaN]), "not a number").toThrow(
		"invalid sink latencies",
	);
	expect(() => sinkSamples([1, Infinity]), "infinite clock").toThrow(
		"invalid sink latencies",
	);
	expect(() => sinkSamples([1, -0.01]), "negative delay").toThrow(
		"invalid sink latencies",
	);
});
test("bench cleanup attempts all closes and rejects incomplete teardown", async () => {
	const calls: string[] = [];
	await expect(
		cleanupBench([
			() => {
				throw Error("worker");
			},
			async () => {
				calls.push("sink");
			},
			() => {
				calls.push("server");
			},
		]),
		"cleanup rejection",
	).rejects.toThrow("worker");
	expect(calls, "all closes").toEqual(["sink", "server"]);
	await expect(
		cleanupBench([() => never], 10),
		"cleanup deadline",
	).rejects.toThrow("benchmark cleanup timed out");
});
