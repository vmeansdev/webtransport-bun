/**
 * Test worker: starts a native connect, then blocks its thread in
 * `Atomics.wait` so nothing queued on its event loop runs until it is
 * terminated. With `take`, it first waits for the connect, so the session
 * is taken and held when the thread blocks.
 *
 * It blocks in `Atomics.wait` rather than a busy loop because Bun's
 * `terminate()` interrupts a wait within milliseconds but can leave a
 * synchronous loop running for seconds, and the environment, with its
 * cleanup, is torn down only once the thread stops.
 */

declare var self: Worker;

self.onmessage = async (event: MessageEvent) => {
	const { port, take } = event.data as { port: number; take: boolean };
	const { connect } = await import("../../src/index.js");
	const connecting = connect(`https://127.0.0.1:${port}/`, {
		tls: { insecureSkipVerify: true },
	});
	if (take) {
		(globalThis as { held?: unknown }).held = await connecting;
	} else {
		connecting.catch(() => {});
	}
	postMessage("blocking");
	Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 20_000);
};
