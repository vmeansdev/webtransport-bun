/**
 * Test worker: starts a native connect, then blocks its thread in
 * `Atomics.wait` so nothing queued on its event loop runs until it is
 * terminated. With `take`, it first waits for the connect, so the session
 * is taken and held when the thread blocks.
 *
 * The parent requests termination before waking the gate. This lets runtimes
 * that cannot interrupt Atomics.wait tear down their worker without running
 * a queued connect callback while the parent is preparing the teardown.
 */

declare var self: Worker;

self.onmessage = async (event: MessageEvent) => {
	const { port, take, gate } = event.data as {
		port: number;
		take: boolean;
		gate: SharedArrayBuffer;
	};
	const { connect } = await import("../../src/index.js");
	const connecting = connect(`https://127.0.0.1:${port}/`, {
		tls: { insecureSkipVerify: true },
	});
	if (take) {
		(globalThis as { held?: unknown }).held = await connecting;
	} else {
		connecting.catch(() => {});
	}
	postMessage({
		blocking: true,
		held: !!(globalThis as { held?: unknown }).held,
	});
	Atomics.wait(new Int32Array(gate), 0, 0, 20_000);
};
