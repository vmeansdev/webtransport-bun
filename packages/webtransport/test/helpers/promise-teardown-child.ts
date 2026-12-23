/**
 * Child process for the promise teardown tests: runs the worker in
 * promise-teardown-worker.ts for one side, connects to or serves it, and
 * terminates it once its session operations are in flight. Prints a
 * `__RESULT__` line and exits 0 only if the process outlives the worker; a
 * promise settled into the worker's freed environment aborts it instead.
 * Runs under Bun and under Node (see node-ts-register.mjs).
 */
import { Worker } from "node:worker_threads";
import type { ClientSession, ServerSession } from "../../src/index.js";
import { connect, createServer } from "../../src/index.js";
import { getNativeOrThrow } from "../../src/native/addon.js";
import { generateCertForNames } from "./certs.js";
import { nextWithTimeout } from "./harness.js";

const side = process.argv[2];
const SIDES = [
	"server",
	"client",
	"client-streams",
	"read-group",
	"tls",
	"streams",
];
if (!SIDES.includes(side ?? "")) throw new Error(`side ${side}`);
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const deadline = setTimeout(() => {
	console.error("the worker never reported its operations in flight");
	process.exit(3);
}, 20_000);

const quiet = () => {};
let served: ServerSession | undefined;
const server =
	side === "client" ||
	side === "client-streams" ||
	side === "read-group" ||
	side === "streams"
		? createServer({
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: (session) => {
					served = session;
					session.closed.catch(quiet);
					// Independent uni receivers for read, batch, feeder and sink.
					const senders: unknown[] = [];
					if (side === "streams")
						for (let i = 0; i < 4; i++)
							session.createUnidirectionalStream().then((writable) => {
								// Keep the send half alive until worker termination.
								senders.push(writable);
								Object.assign(globalThis, { teardownSenders: senders });
								writable.on("error", quiet);
								writable.write(Buffer.from("x"));
							}, quiet);
				},
			})
		: undefined;
let session: ClientSession | undefined;
let startFeeding = () => {};
const certs =
	side === "tls"
		? [
				generateCertForNames(["127.0.0.1"]),
				generateCertForNames(["*.example.test"]),
			]
		: [];
const workerData =
	side === "tls"
		? {
				side,
				certPem: certs[0]?.certPem,
				keyPem: certs[0]?.keyPem,
				sniCertPem: certs[1]?.certPem,
				sniKeyPem: certs[1]?.keyPem,
			}
		: { side, port: server?.address.port };
const worker = new Worker(
	new URL("./promise-teardown-worker.ts", import.meta.url),
	{ workerData },
);

type RecvHandle = {
	feedReadGroup(group: number, key: number, max: number): Promise<unknown>;
};
/** Starts a feeder for each of the worker's read groups on a stream of this
 * process's own; the returned function starts writing to those streams,
 * until the process exits. */
async function feed(groups: number[]): Promise<() => void> {
	if (!server) throw new Error("no server");
	let client: unknown;
	const proto = getNativeOrThrow().ClientSessionHandle.prototype as Record<
		string,
		unknown
	>;
	const readBatch = proto.readDatagramBatch as (...args: unknown[]) => unknown;
	proto.readDatagramBatch = function (this: unknown, ...args: unknown[]) {
		client = this;
		return readBatch.apply(this, args);
	};
	session = await connect(`https://127.0.0.1:${server.address.port}`, {
		tls: { insecureSkipVerify: true },
	});
	session.closed.catch(quiet);
	nextWithTimeout(
		session.incomingDatagrams()[Symbol.asyncIterator](),
		60_000,
		"datagram",
	).catch(quiet);
	await sleep(100);
	const handle = client as { acceptUniStream(): Promise<RecvHandle | null> };
	if (!handle || !served) throw new Error("no session to feed from");
	const chunk = Buffer.alloc(1024, 7);
	const starts: (() => void)[] = [];
	for (const group of groups) {
		const writable = await served.createUnidirectionalStream();
		writable.on("error", quiet);
		// One byte opens the stream to the peer, so it can be accepted.
		writable.write(chunk.subarray(0, 1));
		const recv = await handle.acceptUniStream();
		recv?.feedReadGroup(group, 1, 64 * 1024).catch(quiet);
		starts.push(() => {
			const write = () => {
				while (writable.write(chunk));
			};
			writable.on("drain", write);
			write();
		});
	}
	return () => {
		for (const start of starts) start();
	};
}

const { pending, depth } = await new Promise<{
	pending: string[];
	depth?: Record<string, number>;
}>((resolve, reject) => {
	worker.on("error", reject);
	worker.on("message", async (message) => {
		if (message.port) {
			session = await connect(`https://127.0.0.1:${message.port}`, {
				tls: { insecureSkipVerify: true },
			});
			session.closed.catch(quiet);
		}
		if (message.feed) {
			startFeeding = await feed(message.feed).catch((error) => {
				reject(error);
				return () => {};
			});
			worker.postMessage({ fed: true });
		}
		if (message.ready) resolve(message);
	});
});
clearTimeout(deadline);
await worker.terminate();
startFeeding();
// Wake the terminated server worker’s pending reads and accepts while
// the child is still observing late settlements.
session?.close();
// Release peer credit waits and parked feeds while the process still observes settlement.
if (side === "streams" || side === "client-streams") served?.close();
// A settle routed into the freed environment lands within this window.
await sleep(1500);
await Promise.race([server?.close(), sleep(3000)]);
for (const cert of certs) cert.cleanup();
console.log(`__RESULT__${JSON.stringify({ survived: true, pending, depth })}`);
process.exit(0);
