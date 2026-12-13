import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import type { Duplex, Writable } from "node:stream";
import {
	createServer,
	E_BACKPRESSURE_TIMEOUT,
	type WebTransportError,
} from "../../../src/index.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import { readWithTimeout } from "../../helpers/harness.js";
import { openWTWithRetry } from "../../helpers/network.js";

// A write queued behind a peer that stopped reading must fail at
// backpressureTimeoutMs (it used to pend until the session ended), and a reset
// must free the stream even while data is stalled on flow control, so sibling
// streams in the same session keep working.

const WAIT_MS = 5000;
const BACKPRESSURE_MS = 500;
const INSECURE = { tls: { insecureSkipVerify: true } } as const;

let cert: GeneratedCert | null;
beforeAll(() => {
	cert = generateCertForNames(["localhost", "127.0.0.1"]);
});
afterAll(() => cert?.cleanup());

function within<T>(
	promise: Promise<T>,
	label: string,
	ms = WAIT_MS,
): Promise<T> {
	return Promise.race([
		promise,
		Bun.sleep(ms).then(() => {
			throw new Error(`timed out: ${label}`);
		}),
	]);
}

function writeOnce(
	stream: Writable,
	chunk: Uint8Array,
): Promise<Error | null | undefined> {
	return new Promise((resolve) => {
		stream.write(chunk, (err) => resolve(err));
	});
}

function closed(stream: Writable): Promise<void> {
	return new Promise((resolve) => {
		if (stream.closed) resolve();
		else stream.once("close", () => resolve());
	});
}

async function settles(
	check: () => boolean,
	label: string,
	ms = WAIT_MS,
	detail: () => unknown = () => undefined,
): Promise<void> {
	const deadline = Date.now() + ms;
	while (!check()) {
		if (Date.now() > deadline) {
			const state = detail();
			throw new Error(
				`timed out: ${label}${state === undefined ? "" : ` (${JSON.stringify(state)})`}`,
			);
		}
		await Bun.sleep(25);
	}
}

describe("write deadline and reset under backpressure", () => {
	it("a small-write stall fails at the deadline, reset frees the stream, siblings keep working", async () => {
		if (!cert) throw new Error("certificate generation failed");
		type Outcome = {
			code: unknown;
			elapsedMs: number;
			destroyed: boolean;
			siblingWritten: boolean;
		};
		let resolveOutcome!: (o: Outcome) => void;
		let rejectOutcome!: (e: unknown) => void;
		const outcome = new Promise<Outcome>((res, rej) => {
			resolveOutcome = res;
			rejectOutcome = rej;
		});
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			limits: { backpressureTimeoutMs: BACKPRESSURE_MS },
			onSession: (session) => {
				void (async () => {
					const open = (
						session as unknown as {
							createBidirectionalStream(): Promise<Duplex>;
						}
					).createBidirectionalStream.bind(session);
					const stalled = await open();
					stalled.on("error", () => {});
					const closedP = closed(stalled);
					const chunk = new Uint8Array(512);
					let started = performance.now();
					let failure: Error | null | undefined = null;
					// The peer never reads. Small writes fill the QUIC window, then
					// the 256-command queue, before the 256 KiB byte budget binds.
					const stopAt = Date.now() + 20_000;
					while (!failure && Date.now() < stopAt) {
						started = performance.now();
						failure = await within(
							writeOnce(stalled, chunk),
							"write callback",
							BACKPRESSURE_MS + WAIT_MS,
						);
					}
					const elapsedMs = performance.now() - started;
					await within(closedP, "server stalled stream close");
					// a new stream on the same session must not inherit the stall
					const sibling = await open();
					sibling.on("error", () => {});
					const siblingWrite = await within(
						writeOnce(sibling, new Uint8Array([42])),
						"sibling write",
					);
					// End and drain the sibling, so its slot is released by the stream
					// finishing in both directions. Left open and unread, an abandoned
					// stream is only released when the garbage collector finalises
					// it, which took longer than this test waits on Windows CI.
					sibling.resume();
					sibling.end();
					resolveOutcome({
						code: (failure as WebTransportError | null)?.code,
						elapsedMs,
						destroyed: stalled.destroyed,
						siblingWritten: !siblingWrite,
					});
				})().catch(rejectOutcome);
			},
		});
		const wt = await openWTWithRetry(
			`https://127.0.0.1:${server.address.port}/`,
			INSECURE,
		);
		try {
			const incoming = wt.incomingBidirectionalStreams.getReader();
			const first = await readWithTimeout(incoming, WAIT_MS, "client accept 1");
			if (first.done) throw new Error("no first stream");
			// first.value is never read from

			const result = await within(outcome, "server outcome", 40_000);
			expect(result.code).toBe(E_BACKPRESSURE_TIMEOUT);
			expect(result.destroyed).toBe(true);
			// the write failed at its deadline, with generous scheduling slack
			expect(result.elapsedMs).toBeGreaterThanOrEqual(450);
			expect(result.elapsedMs).toBeLessThan(BACKPRESSURE_MS + 1500);

			await settles(
				() => server.metricsSnapshot().streamsActive <= 1,
				"stalled stream released its slot",
			);

			const second = await readWithTimeout(
				incoming,
				WAIT_MS,
				"client accept 2",
			);
			if (second.done) throw new Error("no sibling stream");
			const reader = second.value.readable.getReader();
			const got = await readWithTimeout(reader, WAIT_MS, "sibling read");
			expect(Array.from(got.value ?? [])).toEqual([42]);
			expect(result.siblingWritten).toBe(true);

			// the client side of the reset stream settles instead of hanging
			const writer = first.value.writable.getWriter();
			await within(
				writer.close().catch(() => undefined),
				"client writable.close() on the reset stream",
			);
			reader.releaseLock();
			await second.value.writable.close().catch(() => {});
			// On a timeout, report what the server still holds.
			await settles(
				() => server.metricsSnapshot().streamsActive === 0,
				"all server streams released",
				WAIT_MS,
				() => {
					const m = server.metricsSnapshot();
					return {
						streamsActive: m.streamsActive,
						sessionsActive: m.sessionsActive,
						queuedBytesGlobal: m.queuedBytesGlobal,
						stalledDestroyed: result.destroyed,
						siblingWritten: result.siblingWritten,
					};
				},
			);
			await settles(
				() => server.metricsSnapshot().queuedBytesGlobal === 0,
				"queued bytes released",
			);
		} finally {
			wt.close();
			await server.close();
		}
	}, 60_000);
});
