import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import {
	createServer,
	openReadSink,
	type ServerSession,
	WebTransport,
	type WebTransportBidirectionalStream,
	type WebTransportServer,
} from "../../../src/index.js";
import { sessionWebStreams } from "../../../src/native/server/server-internals.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import { readWithTimeout, sleep, withTimeout } from "../../helpers/harness.js";

// A native bidi stream holds one slot of maxStreamsPerSessionBidi until both
// of its halves have ended, whichever side ends each half and in whatever
// order. Each case ends one half, checks the slot is still held, ends the
// other and checks it came back; the cap case checks the held slots are the
// ones the server enforces.

const WAIT_MS = 5000;
const CAP = 4;

type Reader<T> = {
	read(): Promise<{ done: boolean; value?: T }>;
	cancel(reason?: unknown): Promise<void>;
	releaseLock(): void;
};

type Ends = {
	reader: Reader<Uint8Array>;
	writer: WritableStreamDefaultWriter<Uint8Array>;
};
type Pair = { server: Ends; client: Ends };

type Rig = {
	server: WebTransportServer;
	session: ServerSession;
	client: WebTransport;
	incoming: Reader<WebTransportBidirectionalStream>;
	close(): Promise<void>;
};

let cert: GeneratedCert | null;
beforeAll(() => {
	cert = generateCertForNames(["localhost", "127.0.0.1"]);
});
afterAll(() => cert?.cleanup());

async function startRig(): Promise<Rig> {
	if (!cert) throw new Error("certificate generation failed");
	let accepted: (s: ServerSession) => void = () => {};
	const next = new Promise<ServerSession>((r) => {
		accepted = r;
	});
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits: { maxStreamsPerSessionBidi: CAP },
		onSession: accepted,
	});
	const client = new WebTransport(`https://127.0.0.1:${server.address.port}`, {
		tls: { insecureSkipVerify: true },
	});
	await withTimeout(client.ready, WAIT_MS, "client ready");
	const session = await withTimeout(next, WAIT_MS, "server session");
	return {
		server,
		session,
		client,
		incoming: session.incomingBidirectionalStreams.getReader(),
		async close() {
			client.close();
			await withTimeout(server.close(), WAIT_MS, "server close");
		},
	};
}

async function withRig(fn: (rig: Rig) => Promise<void>): Promise<void> {
	const rig = await startRig();
	try {
		await fn(rig);
	} finally {
		await rig.close();
	}
}

function active(rig: Rig): number {
	return rig.session.metricsSnapshot().streamsActive;
}

/** Wait (bounded) until the session holds `n` slots. */
async function settlesTo(rig: Rig, n: number, label: string): Promise<void> {
	const deadline = Date.now() + WAIT_MS;
	while (active(rig) !== n) {
		if (Date.now() > deadline) {
			throw new Error(`${label}: streamsActive ${active(rig)}, expected ${n}`);
		}
		await sleep(10);
	}
}

/** The session still holds `n` slots after the other side had time to act. */
async function holds(rig: Rig, n: number, label: string): Promise<void> {
	await sleep(150);
	expect({ label, active: active(rig) }).toEqual({ label, active: n });
}

/**
 * A client-opened stream the server accepted and read one byte from. With
 * `serverWrote`, the server's send half has a running write bridge; without
 * it the half is still lazy.
 */
async function openPair(rig: Rig, serverWrote: boolean): Promise<Pair> {
	const stream = await rig.client.createBidirectionalStream();
	const client = {
		reader: stream.readable.getReader(),
		writer: stream.writable.getWriter(),
	};
	await client.writer.write(Uint8Array.of(1));
	const accepted = await readWithTimeout(rig.incoming, WAIT_MS, "accept");
	if (accepted.done) throw new Error("no incoming stream");
	const server = {
		reader: accepted.value.readable.getReader(),
		writer: accepted.value.writable.getWriter(),
	};
	await readWithTimeout(server.reader, WAIT_MS, "server first read");
	if (serverWrote) {
		await server.writer.write(Uint8Array.of(2));
		await readWithTimeout(client.reader, WAIT_MS, "client first read");
	}
	return { server, client };
}

/** Read (bounded) until the readable ends or fails. */
async function drain(reader: Reader<Uint8Array>) {
	for (let i = 0; i < 100; i++) {
		try {
			const { done } = await readWithTimeout(reader, WAIT_MS, "drain");
			if (done) return;
		} catch {
			return;
		}
	}
}

type Op = (p: Pair) => Promise<unknown>;

/** Ways the server's send half ends. */
const SEND_ENDS: Record<string, Op> = {
	"local FIN": (p) => withTimeout(p.server.writer.close(), WAIT_MS, "close"),
	"local reset": (p) => withTimeout(p.server.writer.abort(7), WAIT_MS, "abort"),
	"peer stop": (p) =>
		withTimeout(p.client.reader.cancel(10), WAIT_MS, "cancel"),
};

/** Ways the server's receive half ends. */
const RECV_ENDS: Record<string, Op> = {
	"local stop": (p) =>
		withTimeout(p.server.reader.cancel(8), WAIT_MS, "cancel"),
	"peer FIN": async (p) => {
		await withTimeout(p.client.writer.close(), WAIT_MS, "peer close");
		await drain(p.server.reader);
	},
	"peer reset": async (p) => {
		await withTimeout(p.client.writer.abort(9), WAIT_MS, "peer abort");
		await drain(p.server.reader);
	},
};

describe("native bidi stream slot", () => {
	for (const serverWrote of [true, false]) {
		const sendKind = serverWrote ? "written" : "never-written";
		for (const [sendName, endSend] of Object.entries(SEND_ENDS)) {
			for (const [recvName, endRecv] of Object.entries(RECV_ENDS)) {
				for (const sendFirst of [true, false]) {
					const [firstName, first, secondName, second] = sendFirst
						? [sendName, endSend, recvName, endRecv]
						: [recvName, endRecv, sendName, endSend];
					test(`${sendKind} send half: ${firstName}, then ${secondName}`, async () => {
						await withRig(async (rig) => {
							const pair = await openPair(rig, serverWrote);
							await settlesTo(rig, 1, "open");
							await first(pair);
							await holds(rig, 1, `after ${firstName}`);
							await second(pair);
							await settlesTo(rig, 0, `after ${secondName}`);
						});
					}, 20_000);
				}
			}
		}
	}

	test("the cap counts streams with one half still open, and only those", async () => {
		await withRig(async (rig) => {
			const pairs: Pair[] = [];
			for (let i = 0; i < CAP; i++)
				pairs.push(await openPair(rig, i % 2 === 0));
			const halfEnds: Op[] = [
				SEND_ENDS["local FIN"] as Op,
				RECV_ENDS["peer FIN"] as Op,
				SEND_ENDS["peer stop"] as Op,
				RECV_ENDS["local stop"] as Op,
			];
			for (let i = 0; i < CAP; i++) await (halfEnds[i] as Op)(pairs[i] as Pair);
			await holds(rig, CAP, "every stream has one half open");

			const over = await rig.client.createBidirectionalStream();
			const overWriter = over.writable.getWriter();
			let refused: unknown = null;
			for (let i = 0; i < 100 && refused === null; i++) {
				await withTimeout(
					overWriter.write(Uint8Array.of(i)),
					WAIT_MS,
					"write",
				).catch((e: { code?: string }) => {
					refused = e.code;
				});
				await sleep(10);
			}
			expect(refused).toBe("E_STOP_SENDING");

			const otherEnds: Op[] = [
				RECV_ENDS["local stop"] as Op,
				SEND_ENDS["local reset"] as Op,
				RECV_ENDS["peer reset"] as Op,
				SEND_ENDS["local FIN"] as Op,
			];
			for (let i = 0; i < CAP; i++)
				await (otherEnds[i] as Op)(pairs[i] as Pair);
			await settlesTo(rig, 0, "every half ended");

			// Held, because a dropped native stream gives its slot back on GC.
			const again: Pair[] = [];
			for (let i = 0; i < CAP; i++) again.push(await openPair(rig, false));
			await settlesTo(rig, CAP, "the freed slots admit as many streams again");
			expect(again).toHaveLength(CAP);
		});
	}, 30_000);
});

describe("native bidi stream slot with a read sink", () => {
	// The sink owns the receive half, so no read ever observes it ending; a
	// never-written send half must still notice the peer's STOP_SENDING.
	async function openSunk(rig: Rig) {
		const stream = await rig.client.createBidirectionalStream();
		const client = {
			reader: stream.readable.getReader(),
			writer: stream.writable.getWriter(),
		};
		await client.writer.write(Uint8Array.of(1));
		const accepted = await readWithTimeout(rig.incoming, WAIT_MS, "accept");
		if (accepted.done) throw new Error("no incoming stream");
		const sink = openReadSink(accepted.value as never, { ringBytes: 65536 });
		return { client, sink };
	}
	type Sunk = Awaited<ReturnType<typeof openSunk>>;

	async function sinkExited(sunk: Sunk): Promise<void> {
		const deadline = Date.now() + WAIT_MS;
		while (sunk.sink.stats().state === "active") {
			if (Date.now() > deadline) throw new Error("sink did not exit");
			await sleep(10);
		}
	}

	const peerStop = (u: Sunk) =>
		withTimeout(u.client.reader.cancel(10), WAIT_MS, "cancel");
	const sinkEnds: Record<string, (u: Sunk) => Promise<unknown>> = {
		"sink close": (u) => withTimeout(u.sink.close(), WAIT_MS, "sink close"),
		"peer FIN": async (u) => {
			await withTimeout(u.client.writer.close(), WAIT_MS, "peer close");
			await sinkExited(u);
		},
		"peer reset": async (u) => {
			await withTimeout(u.client.writer.abort(9), WAIT_MS, "peer abort");
			await sinkExited(u);
		},
	};
	for (const [recvName, endRecv] of Object.entries(sinkEnds)) {
		for (const stopFirst of [true, false]) {
			const [firstName, first, secondName, second] = stopFirst
				? ["peer stop", peerStop, recvName, endRecv]
				: [recvName, endRecv, "peer stop", peerStop];
			test(`never-written send half: ${firstName}, then ${secondName}`, async () => {
				await withRig(async (rig) => {
					const sunk = await openSunk(rig);
					await settlesTo(rig, 1, "open");
					await first(sunk);
					await holds(rig, 1, `after ${firstName}`);
					await second(sunk);
					await settlesTo(rig, 0, `after ${secondName}`);
					await withTimeout(sunk.sink.close(), WAIT_MS, "sink close");
				});
			}, 20_000);
		}
	}
});

describe("native unidirectional stream slot", () => {
	async function incomingUni(rig: Rig) {
		const writable = await rig.client.createUnidirectionalStream();
		const writer = writable.getWriter();
		await writer.write(Uint8Array.of(1));
		const incoming = rig.session
			.incomingUnidirectionalStreams as unknown as ReadableStream<
			ReadableStream<Uint8Array>
		>;
		const r = await readWithTimeout(
			incoming.getReader(),
			WAIT_MS,
			"accept uni",
		);
		if (r.done) throw new Error("no incoming uni");
		return {
			writer,
			reader: (r.value as ReadableStream<Uint8Array>).getReader(),
		};
	}

	async function outgoingUni(rig: Rig) {
		const writable = await sessionWebStreams(
			rig.session,
		).createUnidirectionalStream();
		const writer = writable.getWriter();
		await writer.write(Uint8Array.of(1));
		const r = await readWithTimeout(
			rig.client.incomingUnidirectionalStreams.getReader(),
			WAIT_MS,
			"client accept uni",
		);
		if (r.done) throw new Error("no incoming uni at the client");
		return {
			writer,
			reader: (r.value as ReadableStream<Uint8Array>).getReader(),
		};
	}

	const incomingEnds: Record<
		string,
		(u: Awaited<ReturnType<typeof incomingUni>>) => Promise<unknown>
	> = {
		"read to the peer's FIN": async (u) => {
			await withTimeout(u.writer.close(), WAIT_MS, "peer close");
			await drain(u.reader);
		},
		"the peer's reset read": async (u) => {
			await withTimeout(u.writer.abort(3), WAIT_MS, "peer abort");
			await drain(u.reader);
		},
		"local stop": (u) => withTimeout(u.reader.cancel(4), WAIT_MS, "cancel"),
	};
	for (const [name, end] of Object.entries(incomingEnds)) {
		test(`incoming: ${name}`, async () => {
			await withRig(async (rig) => {
				const u = await incomingUni(rig);
				await settlesTo(rig, 1, "open");
				await end(u);
				await settlesTo(rig, 0, name);
			});
		}, 20_000);
	}

	const outgoingEnds: Record<
		string,
		(u: Awaited<ReturnType<typeof outgoingUni>>) => Promise<unknown>
	> = {
		"local FIN": (u) => withTimeout(u.writer.close(), WAIT_MS, "close"),
		"local reset": (u) => withTimeout(u.writer.abort(5), WAIT_MS, "abort"),
		"peer stop": (u) => withTimeout(u.reader.cancel(6), WAIT_MS, "cancel"),
	};
	for (const [name, end] of Object.entries(outgoingEnds)) {
		test(`outgoing: ${name}`, async () => {
			await withRig(async (rig) => {
				const u = await outgoingUni(rig);
				await settlesTo(rig, 1, "open");
				await end(u);
				await settlesTo(rig, 0, name);
			});
		}, 20_000);
	}
});

describe("native stream teardown", () => {
	test("streams churned through every half state and a session closed under some return slots, handles and tasks to baseline", async () => {
		const rig = await startRig();
		const base = rig.server.metricsSnapshot();
		expect(base.nativeBidiHandlesLive).toBeNumber();
		expect(base.nativeTrackedTasks).toBeNumber();
		const ops: Op[][] = [
			[],
			[SEND_ENDS["local FIN"] as Op],
			[SEND_ENDS["local reset"] as Op],
			[SEND_ENDS["peer stop"] as Op],
			[RECV_ENDS["local stop"] as Op],
			[RECV_ENDS["peer FIN"] as Op],
			[RECV_ENDS["peer reset"] as Op],
		];
		await (async () => {
			for (let round = 0; round < 3; round++) {
				const pairs: Pair[] = [];
				for (let i = 0; i < CAP; i++) {
					const pair = await openPair(rig, (i + round) % 2 === 0);
					for (const op of ops[(i + round * CAP) % ops.length] as Op[])
						await op(pair);
					pairs.push(pair);
				}
				for (const pair of pairs) {
					await withTimeout(
						pair.server.writer.abort(0),
						WAIT_MS,
						"abort",
					).catch(() => {});
					await withTimeout(
						pair.server.reader.cancel(0),
						WAIT_MS,
						"cancel",
					).catch(() => {});
				}
				await settlesTo(rig, 0, `round ${round}`);
			}
			for (let i = 0; i < CAP; i++) {
				const pair = await openPair(rig, i % 2 === 0);
				for (const op of ops[i] as Op[]) await op(pair);
			}
		})();
		rig.session.close();
		await rig.close();
		const settled = () => {
			const m = rig.server.metricsSnapshot();
			return (
				m.streamsActive === 0 &&
				(m.nativeBidiHandlesLive ?? 0) <= (base.nativeBidiHandlesLive ?? 0) &&
				(m.nativeTrackedTasks ?? 0) <= (base.nativeTrackedTasks ?? 0)
			);
		};
		const deadline = Date.now() + 15_000;
		while (!settled() && Date.now() < deadline) {
			Bun.gc(true);
			await sleep(25);
		}
		const m = rig.server.metricsSnapshot();
		expect(m.nativeBidiHandlesLive).toBeNumber();
		expect(m.nativeTrackedTasks).toBeNumber();
		expect({
			streamsActive: m.streamsActive,
			bidiHandlesAboveBase: Math.max(
				0,
				(m.nativeBidiHandlesLive ?? 0) - (base.nativeBidiHandlesLive ?? 0),
			),
			tasksAboveBase: Math.max(
				0,
				(m.nativeTrackedTasks ?? 0) - (base.nativeTrackedTasks ?? 0),
			),
		}).toEqual({
			streamsActive: 0,
			bidiHandlesAboveBase: 0,
			tasksAboveBase: 0,
		});
	}, 60_000);
});
