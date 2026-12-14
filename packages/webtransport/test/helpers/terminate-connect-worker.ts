/** Wake the worker after requesting shutdown. Bun 1.3.14 waits for a
 * synchronous Atomics.wait to return before it disposes the environment. */
export function terminateConnectWorker(worker: Worker, gate: Int32Array): void {
	worker.terminate();
	Atomics.store(gate, 0, 1);
	Atomics.notify(gate, 0);
}
