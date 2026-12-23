/**
 * A worker terminated while its native session has promise operations in
 * flight must leave the process running. The server session's operations
 * (datagram reads, sends and discards, stream accepts and waiting opens,
 * the drain wait) and the client session's datagram and drain operations
 * settle through a threadsafe function the host finalizes at teardown, so a
 * settle after the worker is gone does nothing. They settled through
 * napi-rs's `spawn_future`, whose function has no finalizer: Node aborted
 * the process (uv_mutex_lock in napi_call_threadsafe_function). Bun did not,
 * so the Node run is the one that tells the two apart. Each run is a child
 * process, so an abort fails this test rather than the run.
 */
import { describe, expect, it } from "bun:test";
import {
	runTeardownChild,
	teardownRuntimes,
} from "../../helpers/promise-teardown-run.js";

const PENDING = {
	server: [
		"acceptUniStream",
		"discardDatagram",
		"readDatagramBatch",
		"sendDatagramBatch",
		"openBidiStreamWithin",
		"waitDraining",
	],
	client: ["readDatagramBatch", "sendDatagramBatch", "waitDraining"],
};

describe("a worker terminated with session promises in flight", () => {
	for (const runtime of teardownRuntimes) {
		for (const side of ["server", "client"] as const) {
			it(`leaves the ${runtime} process running (${side} session)`, async () => {
				const { exitCode, stderr, result } = await runTeardownChild(
					runtime,
					side,
				);
				expect({ exitCode, stderr: stderr.includes("panicked") }).toEqual({
					exitCode: 0,
					stderr: false,
				});
				expect(result?.survived).toBe(true);
				// The operations were in flight when the worker went.
				expect([...(result?.pending ?? [])].sort()).toEqual(
					expect.arrayContaining(PENDING[side]),
				);
			}, 45_000);
		}
	}
});
