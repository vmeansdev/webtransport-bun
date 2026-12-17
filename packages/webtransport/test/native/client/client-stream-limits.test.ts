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
import {
	nextWithTimeout,
	withTimeout as within,
} from "../../helpers/harness.js";
import { connectWithRetry } from "../../helpers/network.js";

const TLS = { insecureSkipVerify: true, serverName: "stream-limits.test" };

function idleServer(onSession?: (s: ServerSession) => void) {
	return createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: (s) => onSession?.(s),
	});
}

async function codeOf(p: Promise<unknown>) {
	const err = await within(p, 3000, "local stream refusal").then(
		() => {
			throw new Error("local stream over the cap must reject");
		},
		(error: unknown) => error,
	);
	expect(
		err,
		"local stream refusal must be a WebTransportError",
	).toBeInstanceOf(WebTransportError);
	return (err as WebTransportError).code;
}

describe("client per-session stream caps", () => {
	it("rejects a local open over the cap and admits again once a stream closes", async () => {
		const server = idleServer();
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: TLS,
				limits: { maxStreamsPerSessionBidi: 1, maxStreamsPerSessionUni: 1 },
			},
		);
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
			const early = await Promise.race([
				waiting.then(
					() => "opened",
					() => "rejected",
				),
				Bun.sleep(50).then(() => "pending"),
			]);
			expect(early, "bidi waiter stays pending while first owner is held").toBe(
				"pending",
			);
			bidi.destroy();
			(await within(waiting, 3000, "bidi slot reuse")).destroy();
			uni.destroy();
		} finally {
			client.close();
			await server.close();
		}
	}, 15000);

	it("refuses a peer stream over the cap instead of surfacing it", async () => {
		let accepted!: (session: ServerSession) => void;
		const peer = new Promise<ServerSession>((resolve) => {
			accepted = resolve;
		});
		const server = idleServer(accepted);
		let writer: Writable | undefined;
		let second: Writable | undefined;
		let tick: ReturnType<typeof setInterval> | undefined;
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			{
				tls: TLS,
				limits: { maxStreamsPerSessionUni: 1 },
			},
		);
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
			const refusedWriter = second;
			const refused = new Promise<Error>((resolve) => {
				refusedWriter.once("error", resolve);
			});
			const delivered = nextWithTimeout(incoming, 8000, "second peer stream");
			const unexpected = delivered.then(() => {
				throw new Error("second peer stream delivered or iterator ended");
			});
			const send = () => {
				if (second && !second.destroyed) second.write(new Uint8Array([2]));
			};
			tick = setInterval(send, 50);
			send();
			const error = await within(
				Promise.race([refused, unexpected]),
				5000,
				"peer refusal",
			);
			expect(error).toBeInstanceOf(WebTransportError);
			expect((error as WebTransportError).code).toBe(E_STOP_SENDING);
			expect(writer.destroyed).toBe(false);
			firstStream.destroy();
			clearInterval(tick);
			client.close();
			expect(
				(await delivered).done,
				"refused peer stream must never reach the iterator",
			).toBe(true);
		} finally {
			clearInterval(tick);
			second?.destroy();
			writer?.destroy();
			client.close();
			await server.close();
		}
	}, 20000);
});
