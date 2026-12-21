/**
 * A worker terminated while a native handle has promise operations in flight
 * must leave the process running: a client session's stream opens and
 * accepts and its connection-closed wait, a read group's `next()`, a
 * server's TLS rotations, and the stream handles' reads, writes and finish
 * waits. They were napi-rs `async fn(&self)` methods, whose
 * promise settles through a threadsafe function with no finalizer and whose
 * future borrows the handle: a settle after the worker was gone aborted Node
 * (uv_mutex_lock in napi_call_threadsafe_function), and a handle finalized
 * at teardown was read after it was freed. They now settle through
 * promise_napi with futures that own their state. Each run is a child
 * process, so an abort fails this test rather than the run.
 */
import { describe, expect, it } from "bun:test";
import {
	runTeardownChild,
	type TeardownSide,
	teardownRuntimes,
} from "../../helpers/promise-teardown-run.js";

const PENDING: Record<Exclude<TeardownSide, "server" | "client">, string[]> = {
	"client-streams": [
		"acceptBidiStream",
		"acceptUniStream",
		"connectionClosed",
		"createBidiStream",
		"createUniStream",
	],
	"read-group": ["next"],
	tls: [
		"removeSniCert",
		"replaceSniCerts",
		"setUnknownSniPolicy",
		"updateCert",
	],
	streams: [
		"bidi.feedReadGroup",
		"bidi.sinkWaitExit",
		"bidi.finishWait",
		"bidi.read",
		"bidi.readBatch",
		"bidi.write",
		"uniRecv.feedReadGroup",
		"uniRecv.sinkWaitExit",
		"uniRecv.readBatch",
		"uniRecv.read",
		"uniSend.finishWait",
		"uniSend.write",
	],
};

/** Calls that must be queued in numbers when the worker is terminated: a
 * backlog that drained first would let a settle through napi-rs's
 * threadsafe function pass. The opens wait behind a stream that cannot write
 * its header, the rotations behind each other. */
const DEPTH: Partial<Record<keyof typeof PENDING, Record<string, number>>> = {
	"client-streams": { createBidiStream: 100, createUniStream: 100 },
	tls: { replaceSniCerts: 100 },
};

describe("a worker terminated with handle promises in flight", () => {
	for (const runtime of teardownRuntimes) {
		for (const side of Object.keys(PENDING) as (keyof typeof PENDING)[]) {
			it(`leaves the ${runtime} process running (${side})`, async () => {
				const { exitCode, stderr, result } = await runTeardownChild(
					runtime,
					side,
				);
				expect({ exitCode, stderr: stderr.includes("panicked") }).toEqual({
					exitCode: 0,
					stderr: false,
				});
				expect(result?.survived).toBe(true);
				expect([...(result?.pending ?? [])].sort()).toEqual(
					expect.arrayContaining(PENDING[side]),
				);
				for (const [method, least] of Object.entries(DEPTH[side] ?? {}))
					expect(result?.depth?.[method] ?? 0, method).toBeGreaterThanOrEqual(
						least,
					);
			}, 45_000);
		}
	}
});
