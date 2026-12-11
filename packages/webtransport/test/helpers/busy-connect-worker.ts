/**
 * Test worker: starts a native connect, then keeps its thread busy so the
 * connect's callback cannot run before the worker is terminated.
 */

declare var self: Worker;

self.onmessage = async (event: MessageEvent) => {
	const { port } = event.data as { port: number };
	const { connect } = await import("../../src/index.js");
	void connect(`https://127.0.0.1:${port}/`, {
		tls: { insecureSkipVerify: true },
	}).catch(() => {});
	postMessage("started");
	const until = Date.now() + 20_000;
	while (Date.now() < until) {}
};
