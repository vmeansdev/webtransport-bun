/**
 * A worker terminated with its native server open never calls close, and a
 * runtime need not finalize the server's handle at teardown (Deno 2.9 does
 * not). The worker environment's cleanup hook closes the server as close()
 * would: its sessions close as at a server close, the port stops answering
 * and both event batchers end. A server the worker closed itself is forgotten
 * at its close, so the teardown never closes it again, and a close still in
 * flight when the worker goes finishes on its own server: the handle the
 * worker's runtime finalizes is not what the drain reads.
 */
import { describe, expect, it } from "bun:test";
import dgram from "node:dgram";
import { __TESTING__, connect } from "../../../src/index.js";
import { sleep, waitFor, withTimeout } from "../../helpers/harness.js";

const batchers = (): number =>
	__TESTING__.nativeEventBatchersLiveForTests() ?? Number.NaN;
const unclosed = (): number =>
	__TESTING__.nativeUnclosedServersForTests() ?? Number.NaN;

async function settled(read: () => number, label: string): Promise<number> {
	let previous = Number.NaN;
	return waitFor(
		async () => {
			const before = previous;
			await sleep(100);
			previous = read();
			return before === previous ? previous : Number.NaN;
		},
		Number.isFinite,
		5000,
		0,
		label,
	);
}

/** The server's UDP socket is gone once another socket can take its port. */
async function portReleased(port: number): Promise<boolean> {
	const socket = dgram.createSocket("udp4");
	try {
		await new Promise<void>((resolve, reject) => {
			socket.once("error", reject);
			socket.bind(port, "127.0.0.1", resolve);
		});
		return true;
	} catch {
		return false;
	} finally {
		await new Promise<void>((resolve) => {
			try {
				socket.close(() => resolve());
			} catch {
				resolve();
			}
		});
	}
}

async function startServerWorker(
	close: boolean,
	inFlight = false,
): Promise<{ worker: Worker; port: number }> {
	const worker = new Worker(
		new URL("../../helpers/idle-server-worker.ts", import.meta.url).href,
	);
	const port = await withTimeout(
		new Promise<number>((resolve) => {
			worker.addEventListener("message", (e) => resolve(e.data.port), {
				once: true,
			});
			worker.postMessage({ close, inFlight });
		}),
		8000,
		"the worker's server starts",
	);
	return { worker, port };
}

describe("a worker terminated with its native server", () => {
	it("closes a server the worker never closed", async () => {
		const baseBatchers = await settled(batchers, "batcher count settled");
		const baseUnclosed = await settled(unclosed, "server count settled");
		const { worker, port } = await startServerWorker(false);
		try {
			expect(unclosed(), "the open server is noted").toBe(baseUnclosed + 1);
			expect(batchers(), "the server runs two batchers").toBe(baseBatchers + 2);
			const session = await withTimeout(
				connect(`https://127.0.0.1:${port}`, {
					tls: { insecureSkipVerify: true },
				}),
				5000,
				"session",
			);

			worker.terminate();
			const info = await withTimeout(
				session.closed,
				5000,
				"the session closes with the worker",
			);
			expect(info.code, "closed as at a server close").toBe(3993);
			expect(info.reason).toBe("E_SERVER_CLOSING");
			await waitFor(
				batchers,
				(n) => n === baseBatchers,
				5000,
				25,
				"the batchers end with the worker",
			);
			await waitFor(
				() => portReleased(port),
				(free) => free,
				5000,
				50,
				"the port stops answering",
			);
			expect(unclosed(), "the closed server is forgotten").toBe(baseUnclosed);
		} finally {
			worker.terminate();
		}
	}, 30_000);

	it("never closes again a server the worker closed itself", async () => {
		const baseBatchers = await settled(batchers, "batcher count settled");
		const baseUnclosed = await settled(unclosed, "server count settled");
		const { worker, port } = await startServerWorker(true);
		try {
			expect(unclosed(), "close forgets the server").toBe(baseUnclosed);
			await waitFor(
				batchers,
				(n) => n === baseBatchers,
				5000,
				25,
				"the batchers end with the close",
			);
			expect(await portReleased(port), "the close released the port").toBe(
				true,
			);
			worker.terminate();
			await sleep(300);
			expect(unclosed()).toBe(baseUnclosed);
			expect(batchers()).toBe(baseBatchers);
		} finally {
			worker.terminate();
		}
	}, 30_000);

	it("lets a close in flight finish on its own server when the worker goes", async () => {
		const baseBatchers = await settled(batchers, "batcher count settled");
		const baseUnclosed = await settled(unclosed, "server count settled");
		const { worker, port } = await startServerWorker(false, true);
		try {
			const terminated = performance.now();
			worker.terminate();
			await waitFor(
				batchers,
				(n) => n === baseBatchers,
				5000,
				10,
				"the batchers end with the close",
			);
			// Bun finalizes the handle at teardown. A drain that read the
			// server through it would find no socket witness and wait out
			// its whole socket bound (about a second) before ending.
			expect(
				performance.now() - terminated,
				"the drain ends without waiting out its socket bound",
			).toBeLessThan(500);
			await waitFor(
				() => portReleased(port),
				(free) => free,
				5000,
				50,
				"the port stops answering",
			);
			expect(unclosed(), "the close forgot the server").toBe(baseUnclosed);
		} finally {
			worker.terminate();
		}
	}, 30_000);
});
