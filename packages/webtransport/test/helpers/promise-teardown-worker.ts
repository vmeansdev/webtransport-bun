/**
 * Worker for the promise teardown tests. Each side leaves one native class's
 * promise operations in flight and reports which of its methods still have a
 * promise pending, so the parent terminates it with them unsettled:
 * `server` and `client` hold a session's datagram, accept and drain
 * operations; `client-streams` a client session's stream opens and accepts
 * and its connection-closed wait; `read-group` read groups' `next()`; `tls` a
 * server's TLS rotations. Runs under Bun and under Node's worker_threads.
 */
import { parentPort, workerData } from "node:worker_threads";
import type { ClientSession, ServerSession } from "../../src/index.js";
import { connect, createServer } from "../../src/index.js";
import { getNativeOrThrow } from "../../src/native/addon.js";
import { nextWithTimeout, readWithTimeout, withTimeout } from "./harness.js";

type Side = "server" | "client" | "client-streams" | "read-group" | "tls";
const { side, port } = workerData as { side: Side; port?: number };
const parent = parentPort;
if (!parent) throw new Error("not a worker");
const post = (message: unknown) => parent.postMessage(message);

const pending = new Map<string, number>();
let lastHandle: unknown;
function countPromises(
	handle:
		| "SessionHandle"
		| "ClientSessionHandle"
		| "StreamReadGroup"
		| "ServerHandle",
) {
	const native = getNativeOrThrow() as unknown as Record<
		typeof handle,
		{ prototype: Record<string, unknown> }
	>;
	const proto = native[handle].prototype;
	for (const name of Object.getOwnPropertyNames(proto)) {
		const original = Object.getOwnPropertyDescriptor(proto, name)?.value;
		if (name === "constructor" || typeof original !== "function") continue;
		proto[name] = function (this: unknown, ...args: unknown[]) {
			lastHandle = this;
			const result = original.apply(this, args);
			if (result instanceof Promise) {
				pending.set(name, (pending.get(name) ?? 0) + 1);
				const done = () => {
					const left = (pending.get(name) ?? 1) - 1;
					if (left) pending.set(name, left);
					else pending.delete(name);
				};
				result.then(done, done);
			}
			return result;
		};
	}
}

/** Internal on the server session; the facade keeps it off the type. */
type Discards = { discardIncomingDatagram(ms: number): Promise<unknown> };
const quiet = () => {};
const datagram = () => new Uint8Array(100);

/** Leaves every operation in flight, then reports once they are. */
function hold(session: ServerSession | ClientSession, extra: () => void) {
	session.closed.catch(quiet);
	session.draining.catch(quiet);
	// Each wait outlives the worker, which is terminated long before.
	nextWithTimeout(
		session.incomingDatagrams()[Symbol.asyncIterator](),
		60_000,
		"datagram",
	).catch(quiet);
	extra();
	let rounds = 0;
	const flood = () => {
		session
			.sendDatagramBatch(Array.from({ length: 32 }, datagram))
			.catch(quiet);
		// Sends go on until the worker is terminated.
		if (++rounds === 200) post({ ready: true, pending: [...pending.keys()] });
		setImmediate(flood);
	};
	flood();
}

/** Calls `start` on every turn until the worker is terminated, and reports
 * once it has run `rounds` times. */
function keepGoing(rounds: number, start: () => void) {
	let round = 0;
	const tick = () => {
		start();
		if (++round === rounds) post({ ready: true, pending: [...pending.keys()] });
		setImmediate(tick);
	};
	tick();
}

const tls = { certPem: "", keyPem: "" };
if (side === "client-streams") {
	countPromises("ClientSessionHandle");
	const session = await connect(`https://127.0.0.1:${port}`, {
		tls: { insecureSkipVerify: true },
	});
	session.closed.catch(quiet);
	// A datagram read reaches the session's native handle, which the rest
	// is called on directly: a stream the facade wrapped would start reads
	// and writes of its own, and those belong to the stream handles.
	nextWithTimeout(
		session.incomingDatagrams()[Symbol.asyncIterator](),
		60_000,
		"datagram",
	).catch(quiet);
	await new Promise((resolve) => setTimeout(resolve, 50));
	const handle = lastHandle as Record<
		| "acceptBidiStream"
		| "acceptUniStream"
		| "connectionClosed"
		| "createBidiStream"
		| "createUniStream",
		() => Promise<unknown>
	>;
	if (!handle) throw new Error("no client session handle method ran");
	// The peer opens nothing: the accepts and the connection-closed wait
	// settle when the teardown ends the session, after the worker is gone.
	handle.acceptBidiStream().catch(quiet);
	handle.acceptUniStream().catch(quiet);
	handle.connectionClosed().catch(quiet);
	keepGoing(200, () => {
		handle.createBidiStream().catch(quiet);
		handle.createUniStream().catch(quiet);
	});
} else if (side === "read-group") {
	countPromises("StreamReadGroup");
	const { StreamReadGroup } = getNativeOrThrow() as unknown as {
		StreamReadGroup: new () => {
			readonly id: number;
			prepare(key: number, credit: number): void;
			next(max: number): Promise<unknown>;
		};
	};
	// The parent feeds the groups only once this worker is gone, so each
	// pending next() settles after its environment was torn down.
	const groups = Array.from({ length: 16 }, () => new StreamReadGroup());
	for (const group of groups) {
		group.prepare(1, 1 << 30);
		// Asked again as each settles (the stream's first byte), so one is
		// always pending.
		const ask = (): void => {
			withTimeout(group.next(16), 60_000, "read group next").then(ask, quiet);
		};
		ask();
	}
	post({ feed: groups.map((group) => group.id) });
	parent.once("message", () =>
		post({ ready: true, pending: [...pending.keys()] }),
	);
} else if (side === "tls") {
	countPromises("ServerHandle");
	const { certPem, keyPem, sniCertPem, sniKeyPem } = workerData as Record<
		"certPem" | "keyPem" | "sniCertPem" | "sniKeyPem",
		string
	>;
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem, keyPem },
		onSession: quiet,
	});
	// Each rotation parses every entry's key under the server's lock, so the
	// ones asked for last still run, and settle, after the worker is gone.
	const sni = Array.from({ length: 64 }, (_, i) => ({
		serverName: `n${i}.example.test`,
		certPem: sniCertPem,
		keyPem: sniKeyPem,
	}));
	keepGoing(50, () => {
		server.replaceSniCerts(sni).catch(quiet);
		server.updateCert({ certPem, keyPem }).catch(quiet);
		server.setUnknownSniPolicy("reject").catch(quiet);
		server.removeSniCert("absent.example.test").catch(quiet);
	});
} else if (side === "server") {
	countPromises("SessionHandle");
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls,
		onSession: (session) =>
			hold(session, () => {
				readWithTimeout(
					session.incomingUnidirectionalStreams.getReader(),
					60_000,
					"uni stream",
				).catch(quiet);
				(session as ServerSession & Discards)
					.discardIncomingDatagram(60_000)
					.catch(quiet);
				// Past the peer's stream limit, so the rest wait for capacity.
				for (let i = 0; i < 400; i++)
					session
						.createBidirectionalStream({ waitUntilAvailable: true })
						.catch(quiet);
			}),
	});
	post({ port: server.address.port });
} else {
	countPromises("ClientSessionHandle");
	const session = await connect(`https://127.0.0.1:${port}`, {
		tls: { insecureSkipVerify: true },
	});
	hold(session, () => {});
}
