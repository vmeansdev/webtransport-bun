/**
 * Rig for test/cross-engine/close-waits-for-fin-ack-*-server.test.ts: a `/portable`
 * server and a W3C client of either engine that talk through a loopback UDP
 * forwarder whose two directions can be cut and restored, and streams of each
 * kind opened by either side with a reader on the other.
 */

import { readWithTimeout, withTimeout } from "./harness.js";
import {
	type Engine,
	type Loose,
	openClient,
	startServer,
	WAIT_MS,
} from "./session-end-writers.js";

export type Side = "client" | "server";
export type Kind = "uni" | "bidi";

export const sleep = (ms: number) =>
	new Promise<"pending">((r) => setTimeout(() => r("pending"), ms));

/** How `p` ended within `ms`: resolved, still pending, or the error's code. */
export async function outcome(p: Promise<unknown>, ms: number) {
	const settled = await Promise.race([
		p.then(
			() => ({ settled: "resolved" }),
			(e: Loose) => ({
				settled: "rejected",
				code: e?.code ?? e?.name,
				sec: e?.streamErrorCode ?? null,
			}),
		),
		sleep(ms).then(() => ({ settled: "pending" })),
	]);
	return settled as { settled: string; code?: string; sec?: number | null };
}

/** A forwarder in front of `serverPort`; `up` is client→server. */
async function udpForwarder(serverPort: number) {
	const cut = { up: false, down: false };
	let client: { port: number; address: string } | null = null;
	let front: Loose = null;
	const back = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(_s, data) {
				if (!cut.down && client) front.send(data, client.port, client.address);
			},
		},
	});
	front = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(_s, data, port, address) {
				client = { port, address };
				if (!cut.up) back.send(data, serverPort, "127.0.0.1");
			},
		},
	});
	return {
		port: front.port as number,
		cut,
		close() {
			front.close();
			back.close();
		},
	};
}

/**
 * A connected pair. With `idle` the client asks for a 2 s idle timeout,
 * which bounds how long a cut connection lives on either engine.
 */
export async function finAckRig(
	server: Engine,
	client: Engine,
	cleanups: (() => unknown)[],
	idle = false,
) {
	const srv = await startServer(server, cleanups, false, true);
	const fwd = await udpForwarder(srv.port);
	cleanups.push(() => fwd.close());
	const c = await openClient(client, "w3c", fwd.port, cleanups, idle);
	await withTimeout(
		(async () => {
			while (srv.sessions.length < 1) await Bun.sleep(5);
		})(),
		WAIT_MS,
		"server session",
	);
	const session = srv.sessions[0];
	const ends = { client: c.wt, server: session } as Record<Side, Loose>;
	return {
		ends,
		/** Stop (or with `on` false, resume) what `from` sends to its peer. */
		cut(from: Side, on = true) {
			fwd.cut[from === "client" ? "up" : "down"] = on;
		},
		cutBoth() {
			fwd.cut.up = true;
			fwd.cut.down = true;
		},
		closeSession(side: Side) {
			if (side === "client") c.close();
			else session.close({ code: 7, reason: "bye" });
		},
	};
}

/** Open a stream on `sender`, write one byte, and accept it on `receiver`. */
export async function openPair(sender: Loose, receiver: Loose, kind: Kind) {
	const opened: Loose =
		kind === "uni"
			? await withTimeout(sender.createUnidirectionalStream(), WAIT_MS, "open")
			: await withTimeout(sender.createBidirectionalStream(), WAIT_MS, "open");
	const writer = (kind === "uni" ? opened : opened.writable).getWriter();
	writer.closed.catch(() => {});
	await withTimeout(writer.write(Uint8Array.of(1)), WAIT_MS, "first write");
	const incoming =
		kind === "uni"
			? receiver.incomingUnidirectionalStreams
			: receiver.incomingBidirectionalStreams;
	const accept = incoming.getReader();
	const { value } = await readWithTimeout<Loose>(
		accept,
		WAIT_MS,
		`accept ${kind}`,
	);
	accept.releaseLock();
	const reader = (kind === "uni" ? value : value.readable).getReader();
	// The test holds both stream objects: a collected native stream stops.
	return { writer, reader, held: [opened, value] };
}

/**
 * Read until the end of stream or `ms` passes (which cancels the reader); the
 * byte count and how the stream ended.
 */
export async function drain(reader: Loose, ms: number) {
	const deadline = performance.now() + ms;
	let bytes = 0;
	for (;;) {
		const left = Math.max(1, deadline - performance.now());
		try {
			const next = await readWithTimeout<Uint8Array>(reader, left, "drain");
			if (next.done) return { bytes, end: "fin" };
			bytes += next.value.byteLength;
		} catch (error) {
			const e = error as Loose;
			if (String(e?.message).startsWith("timeout after"))
				return { bytes, end: "pending" };
			return { bytes, end: String(e?.code ?? e) };
		}
	}
}
