/**
 * Worker for the session promise teardown test. It holds one native session,
 * the server's (`side: "server"`) or the client's, leaves that session
 * handle's promise operations in flight, and reports which of its native
 * methods still have a promise pending, so the parent terminates it with
 * them unsettled. Runs under Bun and under Node's worker_threads.
 */
import { parentPort, workerData } from "node:worker_threads";
import type { ClientSession, ServerSession } from "../../src/index.js";
import { connect, createServer } from "../../src/index.js";
import { getNativeOrThrow } from "../../src/native/addon.js";
import { nextWithTimeout, readWithTimeout } from "./harness.js";

type Side = "server" | "client";
const { side, port } = workerData as { side: Side; port?: number };
const parent = parentPort;
if (!parent) throw new Error("not a worker");
const post = (message: unknown) => parent.postMessage(message);

const pending = new Map<string, number>();
function countPromises(handle: "SessionHandle" | "ClientSessionHandle") {
	const proto = getNativeOrThrow()[handle].prototype as Record<string, unknown>;
	for (const name of Object.getOwnPropertyNames(proto)) {
		const original = Object.getOwnPropertyDescriptor(proto, name)?.value;
		if (name === "constructor" || typeof original !== "function") continue;
		proto[name] = function (this: unknown, ...args: unknown[]) {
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

const tls = { certPem: "", keyPem: "" };
if (side === "server") {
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
