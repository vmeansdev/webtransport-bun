import type { WasmStream } from "../api.js";

// Only incoming streams enter this scope. Conversion can throw even after
// the read side exists, before a bidi pair reaches the queue.
const transfers = new WeakMap<WasmStream, (() => void) | null>();

export function beginTransfer(stream: WasmStream) {
	transfers.set(stream, null);
}

export function onAbandon(stream: WasmStream, cleanup: () => void) {
	if (transfers.has(stream)) transfers.set(stream, cleanup);
}

export function finishTransfer(stream: WasmStream, delivered: boolean) {
	const cleanup = transfers.get(stream);
	transfers.delete(stream);
	if (!delivered) cleanup?.();
}
