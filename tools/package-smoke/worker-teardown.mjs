import assert from "node:assert/strict";
import dgram from "node:dgram";

// A terminated worker never closes its server or the client sessions it
// holds, and a runtime need not finalize their handles at teardown (Deno 2.9
// does not). The addon's environment cleanup hooks must close them in every
// runtime: the server's sessions close as at a server close, its event
// batchers end and its port is released, and the parent's server sees the
// worker's client session go. A close the worker left in flight must finish
// without taking the process down (Node aborted when its promise settled into
// the torn-down worker).

const DEADLINE_MS = 8_000;

function delay(milliseconds) {
	return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

async function until(read, label) {
	const deadline = Date.now() + DEADLINE_MS;
	let last;
	while (Date.now() < deadline) {
		last = await read();
		if (last === true) return;
		await delay(50);
	}
	throw new Error(`${label} not reached within ${DEADLINE_MS}ms (${last})`);
}

async function bounded(promise, label) {
	let timer;
	return Promise.race([
		promise,
		new Promise((_, reject) => {
			timer = setTimeout(
				() => reject(new Error(`${label} timed out after ${DEADLINE_MS}ms`)),
				DEADLINE_MS,
			);
		}),
	]).finally(() => clearTimeout(timer));
}

async function portReleased(port) {
	const socket = dgram.createSocket("udp4");
	const bound = await new Promise((resolve) => {
		socket.once("error", () => resolve(false));
		socket.bind(port, "127.0.0.1", () => resolve(true));
	});
	await new Promise((resolve) => {
		try {
			socket.close(resolve);
		} catch {
			resolve();
		}
	});
	return bound;
}

async function startWorker(parentPort) {
	const url = new URL("./server-worker.mjs", import.meta.url);
	if (typeof globalThis.Worker === "function") {
		const worker = new Worker(url.href, { type: "module" });
		const port = new Promise((resolve) =>
			worker.addEventListener("message", (e) => resolve(e.data.port), {
				once: true,
			}),
		);
		worker.postMessage({ parentPort });
		return { port: await bounded(port, "worker server start"), worker };
	}
	const { Worker: NodeWorker } = await import("node:worker_threads");
	const worker = new NodeWorker(url);
	const port = new Promise((resolve) =>
		worker.once("message", (m) => resolve(m.port)),
	);
	worker.postMessage({ parentPort });
	return { port: await bounded(port, "worker server start"), worker };
}

export async function workerTeardown(connect, createServer, testing) {
	const parent = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
	});
	try {
		await workerTeardownAgainst(parent, connect, testing);
	} finally {
		await bounded(parent.close(), "parent server close");
	}
}

async function workerTeardownAgainst(parent, connect, testing) {
	const batchers = () => testing.nativeEventBatchersLiveForTests();
	const unclosed = () => testing.nativeUnclosedServersForTests();
	const baseBatchers = batchers();
	const baseUnclosed = unclosed();
	assert.equal(typeof baseBatchers, "number", "batcher diagnostic present");
	assert.equal(typeof baseUnclosed, "number", "server diagnostic present");
	const { port, worker } = await startWorker(parent.address.port);
	try {
		// The closing server stays noted until its drain ends, which may or
		// may not be before the terminate below.
		const noted = unclosed();
		assert.ok(
			noted === baseUnclosed + 1 || noted === baseUnclosed + 2,
			`the worker's open server is noted, its closing one until drained (${noted - baseUnclosed})`,
		);
		await until(
			() => parent.metricsSnapshot().sessionsActive === 1,
			"the worker's client session reaches the parent",
		);
		const session = await bounded(
			connect(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			}),
			"connect to the worker's server",
		);
		await worker.terminate();
		const info = await bounded(session.closed, "session close at teardown");
		assert.equal(info.code, 3993, "closed as at a server close");
		await until(() => batchers() === baseBatchers, "every batcher ends");
		await until(() => portReleased(port), "the port stops answering");
		assert.equal(unclosed(), baseUnclosed, "the closed server is forgotten");
		await until(
			() => parent.metricsSnapshot().sessionsActive === 0,
			"the worker's client session closes",
		);
	} finally {
		await worker.terminate();
	}
}
