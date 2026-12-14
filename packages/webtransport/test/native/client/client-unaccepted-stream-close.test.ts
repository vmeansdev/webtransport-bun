/**
 * A client-created bidi stream whose peer ended the session must error its
 * readable with E_SESSION_CLOSED, not end it as if the peer had finished it.
 * This holds whether or not the server ever accepted the stream; only a stream
 * the peer really FINed ends cleanly.
 */

import { describe, expect, it } from "bun:test";
import { once } from "node:events";
import type { ReadableStreamDefaultReader } from "node:stream/web";
import {
	connect,
	createServer,
	type ServerSession,
	WebTransport,
} from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { readWithTimeout } from "../../helpers/harness.js";

const within = <T>(p: Promise<T>, ms: number, label: string): Promise<T> =>
	Promise.race([
		p,
		Bun.sleep(ms).then(() => {
			throw new Error(`timeout: ${label}`);
		}),
	]);

type Harness = {
	port: number;
	session: Promise<ServerSession>;
	stop: () => Promise<void>;
};

function startServer(): Harness {
	const cert = generateCertForNames(["localhost", "127.0.0.1"]);
	let gotSession!: (s: ServerSession) => void;
	const session = new Promise<ServerSession>((r) => {
		gotSession = r;
	});
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (s) => gotSession(s),
	});
	return {
		port: server.address.port,
		session,
		stop: async () => {
			try {
				await within(server.close(), 5000, "server close");
			} finally {
				cert.cleanup();
			}
		},
	};
}

async function expectPeerPayload(
	reader: ReadableStreamDefaultReader<Uint8Array>,
) {
	const bytes: number[] = [];
	while (bytes.length < 3) {
		const part = await readWithTimeout(reader, 5000, "peer bytes");
		if (part.done || !part.value.length) throw new Error("short peer payload");
		bytes.push(...part.value);
	}
	expect(bytes).toEqual([7, 8, 9]);
}

type Settled = "pending" | { done: boolean } | { error: string };

function track(read: Promise<{ done: boolean }>): { value: Settled } {
	const box: { value: Settled } = { value: "pending" };
	read.then(
		(r) => {
			box.value = { done: r.done };
		},
		(e: { code?: string }) => {
			box.value = { error: e?.code ?? String(e) };
		},
	);
	return box;
}

async function outcome(box: { value: Settled }): Promise<Settled> {
	const deadline = Date.now() + 5000;
	while (box.value === "pending" && Date.now() < deadline) await Bun.sleep(20);
	return box.value;
}

describe("client bidi stream read when the server closes the session", () => {
	it("unaccepted stream: the pending read rejects E_SESSION_CLOSED", async () => {
		const h = startServer();
		try {
			const wt = new WebTransport(`https://127.0.0.1:${h.port}/x`, {
				tls: { insecureSkipVerify: true },
			});
			await within(wt.ready, 5000, "ready");
			const bidi = await wt.createBidirectionalStream();
			await within(
				bidi.writable.getWriter().write(new Uint8Array([1])),
				5000,
				"write",
			);
			const pending = track(
				readWithTimeout(bidi.readable.getReader(), 5000, "client read"),
			);
			await Bun.sleep(50);
			const session = await within(h.session, 5000, "server session");
			expect(pending.value).toBe("pending");
			session.close({ code: 77, reason: "abort mid-stream" });
			expect(await outcome(pending)).toEqual({ error: "E_SESSION_CLOSED" });
		} finally {
			await h.stop();
		}
	}, 30_000);

	it("unaccepted stream: a read issued after the close rejects E_SESSION_CLOSED", async () => {
		const h = startServer();
		try {
			const wt = new WebTransport(`https://127.0.0.1:${h.port}/x`, {
				tls: { insecureSkipVerify: true },
			});
			await within(wt.ready, 5000, "ready");
			const bidi = await wt.createBidirectionalStream();
			await within(
				bidi.writable.getWriter().write(new Uint8Array([1])),
				5000,
				"write",
			);
			const session = await within(h.session, 5000, "server session");
			session.close({ code: 77, reason: "abort mid-stream" });
			await within(wt.closed, 5000, "client closed");
			const late = track(
				readWithTimeout(bidi.readable.getReader(), 5000, "client read"),
			);
			expect(await outcome(late)).toEqual({ error: "E_SESSION_CLOSED" });
		} finally {
			await h.stop();
		}
	}, 30_000);

	it("accepted stream with bytes sent: the pending read rejects E_SESSION_CLOSED (control)", async () => {
		const h = startServer();
		try {
			const wt = new WebTransport(`https://127.0.0.1:${h.port}/x`, {
				tls: { insecureSkipVerify: true },
			});
			await within(wt.ready, 5000, "ready");
			const bidi = await wt.createBidirectionalStream();
			await within(
				bidi.writable.getWriter().write(new Uint8Array([1])),
				5000,
				"write",
			);
			const session = await within(h.session, 5000, "server session");
			const incoming = session.incomingBidirectionalStreams.getReader();
			const accepted = await readWithTimeout(incoming, 5000, "accept");
			const peer = accepted.value as { writable: WritableStream<Uint8Array> };
			await peer.writable.getWriter().write(new Uint8Array([7, 8, 9]));
			const reader = bidi.readable.getReader();
			await expectPeerPayload(reader);
			const pending = track(readWithTimeout(reader, 5000, "pending read"));
			await Bun.sleep(50);
			expect(pending.value).toBe("pending");
			session.close({ code: 77, reason: "abort mid-stream" });
			expect(await outcome(pending)).toEqual({ error: "E_SESSION_CLOSED" });
		} finally {
			await h.stop();
		}
	}, 30_000);

	it("delivered stream left alone on a live session: the client read stays pending, then errors on close", async () => {
		const h = startServer();
		try {
			const wt = new WebTransport(`https://127.0.0.1:${h.port}/x`, {
				tls: { insecureSkipVerify: true },
			});
			await within(wt.ready, 5000, "ready");
			const bidi = await wt.createBidirectionalStream();
			await within(
				bidi.writable.getWriter().write(new Uint8Array([1])),
				5000,
				"write",
			);
			const session = await within(h.session, 5000, "server session");
			const incoming = session.incomingBidirectionalStreams.getReader();
			const accepted = await readWithTimeout(incoming, 5000, "accept");
			expect(accepted.done).toBe(false);
			const pending = track(
				readWithTimeout(bidi.readable.getReader(), 5000, "client read"),
			);
			await Bun.sleep(300);
			expect(pending.value).toBe("pending");
			session.close({ code: 77, reason: "done" });
			expect(await outcome(pending)).toEqual({ error: "E_SESSION_CLOSED" });
		} finally {
			await h.stop();
		}
	}, 30_000);

	it("control: a stream the server FINed then closed reads data and a clean EOF", async () => {
		const h = startServer();
		try {
			const wt = new WebTransport(`https://127.0.0.1:${h.port}/x`, {
				tls: { insecureSkipVerify: true },
			});
			await within(wt.ready, 5000, "ready");
			const bidi = await wt.createBidirectionalStream();
			await within(
				bidi.writable.getWriter().write(new Uint8Array([1])),
				5000,
				"write",
			);
			const session = await within(h.session, 5000, "server session");
			const incoming = session.incomingBidirectionalStreams.getReader();
			const accepted = await readWithTimeout(incoming, 5000, "accept");
			const peer = accepted.value as { writable: WritableStream<Uint8Array> };
			const w = peer.writable.getWriter();
			await w.write(new Uint8Array([7, 8, 9]));
			await within(w.close(), 5000, "server FIN");
			const reader = bidi.readable.getReader();
			await expectPeerPayload(reader);
			const end = await readWithTimeout(reader, 5000, "eof read");
			expect(end.done).toBe(true);
			session.close({ code: 1, reason: "bye" });
			await within(wt.closed, 5000, "client closed");
		} finally {
			await h.stop();
		}
	}, 30_000);
});

describe("Node-stream client bidi when the server closes the session", () => {
	it("unaccepted stream: the Duplex errors E_SESSION_CLOSED and does not emit 'end'", async () => {
		const h = startServer();
		try {
			const client = await connect(`https://127.0.0.1:${h.port}/x`, {
				tls: { insecureSkipVerify: true },
			});
			const duplex = await client.createBidirectionalStream();
			let ended = false;
			duplex.on("end", () => {
				ended = true;
			});
			const closed = new Promise<void>((resolve) =>
				duplex.once("close", () => resolve()),
			);
			const failed = once(duplex, "error").then(
				([e]) => (e as { code?: string }).code,
			);
			duplex.on("data", () => {});
			duplex.write(new Uint8Array([1]));
			await Bun.sleep(50);
			const session = await within(h.session, 5000, "server session");
			session.close({ code: 77, reason: "abort mid-stream" });
			expect(await within(failed, 5000, "duplex error")).toBe(
				"E_SESSION_CLOSED",
			);
			await within(closed, 5000, "duplex close");
			expect(ended).toBe(false);
		} finally {
			await h.stop();
		}
	}, 30_000);
});
