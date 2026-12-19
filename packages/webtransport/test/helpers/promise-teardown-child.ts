/**
 * Child process for the session promise teardown test: runs the worker in
 * promise-teardown-worker.ts for one side, connects to or serves it, and
 * terminates it once its session operations are in flight. Prints a
 * `__RESULT__` line and exits 0 only if the process outlives the worker; a
 * promise settled into the worker's freed environment aborts it instead.
 * Runs under Bun and under Node (see node-ts-register.mjs).
 */
import { Worker } from "node:worker_threads";
import type { ClientSession } from "../../src/index.js";
import { connect, createServer } from "../../src/index.js";

const side = process.argv[2];
if (side !== "server" && side !== "client") throw new Error(`side ${side}`);
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const deadline = setTimeout(() => {
	console.error("the worker never reported its operations in flight");
	process.exit(3);
}, 20_000);

const server =
	side === "client"
		? createServer({
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: (session) => {
					session.closed.catch(() => {});
				},
			})
		: undefined;
let session: ClientSession | undefined;
const worker = new Worker(
	new URL("./promise-teardown-worker.ts", import.meta.url),
	{ workerData: { side, port: server?.address.port } },
);
const pending = await new Promise<string[]>((resolve, reject) => {
	worker.on("error", reject);
	worker.on("message", async (message) => {
		if (message.port) {
			session = await connect(`https://127.0.0.1:${message.port}`, {
				tls: { insecureSkipVerify: true },
			});
			session.closed.catch(() => {});
		}
		if (message.ready) resolve(message.pending);
	});
});
clearTimeout(deadline);
await worker.terminate();
// A settle routed into the freed environment lands within this window.
await sleep(1500);
session?.close();
await Promise.race([server?.close(), sleep(3000)]);
console.log(`__RESULT__${JSON.stringify({ survived: true, pending })}`);
process.exit(0);
