/**
 * Test worker: starts a native server, reports its port, then blocks its
 * thread in `Atomics.wait`, so no session event the server queues for it is
 * ever taken. The parent tears it down with `terminateConnectWorker`.
 */

declare var self: Worker;

self.onmessage = async (event: MessageEvent) => {
	const { gate } = event.data as { gate: SharedArrayBuffer };
	const { createServer } = await import("../../src/index.js");
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
	});
	postMessage({ port: server.address.port });
	Atomics.wait(new Int32Array(gate), 0, 0, 30_000);
};
