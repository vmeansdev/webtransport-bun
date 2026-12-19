/**
 * A native server's event batcher stops draining while its JS callback holds
 * a full backlog of untaken batches. A worker torn down with that backlog
 * still ends the batcher, so nothing outlives the worker: the runtime either
 * runs the queued conversions as it tears the environment down (Bun 1.4.5
 * does, taking every batch) or finalizes the callback, and either one
 * releases the wait.
 */
import { describe, expect, it } from "bun:test";
import {
	__TESTING__,
	type ClientSession,
	connect,
} from "../../../src/index.js";
import { sleep, waitFor, withTimeout } from "../../helpers/harness.js";
import { terminateConnectWorker } from "../../helpers/terminate-connect-worker.js";

const live = (): number =>
	__TESTING__.nativeEventBatchersLiveForTests() ?? Number.NaN;

/** The server keeps 8 session batches untaken (512 slots / 64 per batch). */
const SESSIONS = 16;

describe("a worker torn down with a full event backlog", () => {
	it("ends the server's event batchers with the worker", async () => {
		let previous = Number.NaN;
		const baseline = await waitFor(
			async () => {
				const before = previous;
				await sleep(100);
				previous = live();
				return before === previous ? previous : Number.NaN;
			},
			Number.isFinite,
			5000,
			0,
			"batcher count settled",
		);
		const worker = new Worker(
			new URL("../../helpers/blocked-server-worker.ts", import.meta.url).href,
		);
		const gate = new Int32Array(new SharedArrayBuffer(4));
		const sessions: ClientSession[] = [];
		try {
			const port = await withTimeout(
				new Promise<number>((resolve) => {
					worker.addEventListener("message", (e) => resolve(e.data.port), {
						once: true,
					});
					worker.postMessage({ gate: gate.buffer });
				}),
				8000,
				"the worker's server starts",
			);
			expect(live(), "the worker's server runs two batchers").toBe(
				baseline + 2,
			);
			// One session per flush interval, so each is a batch of its own and
			// the blocked worker leaves more than the backlog limit untaken.
			for (let i = 0; i < SESSIONS; i++) {
				sessions.push(
					await withTimeout(
						connect(`https://127.0.0.1:${port}`, {
							tls: { insecureSkipVerify: true },
						}),
						5000,
						`session ${i}`,
					),
				);
				await sleep(20);
			}
			expect(live(), "a full backlog pauses the batcher, never ends it").toBe(
				baseline + 2,
			);

			terminateConnectWorker(worker, gate);
			await waitFor(
				live,
				(n) => n === baseline,
				5000,
				25,
				"the batchers end with the worker",
			);
		} finally {
			terminateConnectWorker(worker, gate);
			for (const session of sessions) session.close();
		}
	}, 30_000);
});
