/**
 * Client `limits.maxStreamsPerSessionBidi` / `maxStreamsPerSessionUni`: the
 * client enforces them the way the server does. Local opens over the cap
 * reject with E_LIMIT_EXCEEDED; peer streams over the cap are refused (reset /
 * STOP_SENDING) rather than surfaced. The admission logic itself is unit-tested
 * in crates/native/src/client.rs.
 */

import { describe, expect, it } from "bun:test";
import type { Readable, Writable } from "node:stream";
import {
	createServer,
	E_LIMIT_EXCEEDED,
	E_STOP_SENDING,
	type ServerSession,
	WebTransportError,
} from "../../../src/index.js";
import { nextWithTimeout } from "../../helpers/harness.js";
import { connectWithRetry, nextPort } from "../../helpers/network.js";

const TLS = { insecureSkipVerify: true, serverName: "stream-limits.test" };

function idleServer(port: number, onSession?: (s: ServerSession) => void) {
	return createServer({
		port,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: (s) => onSession?.(s),
	});
}

async function codeOf(p: Promise<unknown>): Promise<string | undefined> {
	try {
		const value = (await p) as { destroy?: () => void };
		value.destroy?.();
		return undefined;
	} catch (err) {
		return err instanceof WebTransportError ? err.code : String(err);
	}
}

function within<T>(p: Promise<T>, ms: number, what: string): Promise<T> {
	return Promise.race([
		p,
		Bun.sleep(ms).then(() => {
			throw new Error(`timeout: ${what}`);
		}),
	]);
}

describe("client per-session stream caps", () => {
	it("rejects a local open over the cap and admits again once a stream closes", async () => {
		const port = nextPort(26820, 1000);
		const server = idleServer(port);
		const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
			tls: TLS,
			limits: { maxStreamsPerSessionBidi: 1, maxStreamsPerSessionUni: 1 },
		});
		try {
			const bidi = await client.createBidirectionalStream();
			expect(await codeOf(client.createBidirectionalStream())).toBe(
				E_LIMIT_EXCEEDED,
			);

			const uni = await client.createUnidirectionalStream();
			expect(await codeOf(client.createUnidirectionalStream())).toBe(
				E_LIMIT_EXCEEDED,
			);

			const waiting = client.createBidirectionalStream({
				waitUntilAvailable: true,
			});
			await Bun.sleep(50);
			bidi.destroy();
			(await within(waiting, 3000, "bidi slot reuse")).destroy();
			uni.destroy();
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("refuses a peer stream over the cap instead of surfacing it", async () => {
		const port = nextPort(26820, 1000);
		let accepted!: (session: ServerSession) => void;
		const peer = new Promise<ServerSession>((resolve) => {
			accepted = resolve;
		});
		const server = idleServer(port, accepted);
		let writer: Writable | undefined;
		let second: Writable | undefined;
		let tick: ReturnType<typeof setInterval> | undefined;
		const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
			tls: TLS,
			limits: { maxStreamsPerSessionUni: 1 },
		});
		try {
			const incoming = client
				.incomingUnidirectionalStreams()
				[Symbol.asyncIterator]();
			const session = await within(peer, 5000, "server session");
			writer = await within(
				session.createUnidirectionalStream(),
				5000,
				"first open",
			);
			writer.write(new Uint8Array([1]));
			const first = await nextWithTimeout(incoming, 5000, "first peer stream");
			expect(first.done).toBe(false);
			const firstStream = first.value as Readable;
			const byte = new Promise<number>((resolve, reject) => {
				firstStream.once("error", reject);
				firstStream.once("data", (chunk) => resolve(chunk[0]));
			});
			expect(await within(byte, 5000, "first byte")).toBe(1);

			// Keep the admitted writer alive until the peer refuses the next one.
			second = await within(
				session.createUnidirectionalStream(),
				5000,
				"second open",
			);
			const refused = new Promise<Error>((resolve) => {
				second!.once("error", resolve);
			});
			const delivered = nextWithTimeout(
				incoming,
				8000,
				"second peer stream",
			).then(() => {
				throw new Error("second peer stream delivered or iterator ended");
			});
			const send = () => {
				if (second && !second.destroyed) second.write(new Uint8Array([2]));
			};
			tick = setInterval(send, 50);
			send();
			const error = await within(
				Promise.race([refused, delivered]),
				5000,
				"peer refusal",
			);
			expect(error).toBeInstanceOf(WebTransportError);
			expect((error as WebTransportError).code).toBe(E_STOP_SENDING);
			expect(writer.destroyed).toBe(false);
			firstStream.destroy();
		} finally {
			clearInterval(tick);
			second?.destroy();
			writer?.destroy();
			client.close();
			await server.close();
		}
	}, 20000);
});
