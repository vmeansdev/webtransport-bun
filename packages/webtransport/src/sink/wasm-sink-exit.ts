import { I32_HEAD } from "./sink-layout.js";
import type { RingWriter } from "./sink-ring-writer.js";

/** A terminal can arrive while a producer still owns a chunk. Both the
 * terminal callbacks and the drain's release path must finish before exit. */
export function wasmSinkExit(writer: RingWriter, words: Int32Array) {
	let draining = false;
	let finished = false;
	let failure: Error | undefined;
	let settle!: () => void;
	const done = new Promise<void>((resolve) => {
		settle = resolve;
	});
	function checkExit() {
		if (!finished || draining) return;
		try {
			writer.setExited();
		} catch (cause) {
			failure ??= new Error("E_SINK_INTERNAL: exit notification failed", {
				cause,
			});
		}
		settle();
	}
	return {
		beginDrain() {
			if (draining || finished) return false;
			draining = true;
			return true;
		},
		endDrain() {
			draining = false;
			checkExit();
		},
		terminal(publish: () => boolean, stop?: () => void) {
			try {
				if (!publish()) throw new Error("terminal already committed");
			} catch (cause) {
				failure = new Error("E_SINK_INTERNAL: terminal publication failed", {
					cause,
				});
			}
			// A stalled producer must not depend on a consumer to wake it.
			Atomics.notify(words, I32_HEAD);
			try {
				stop?.();
			} catch {
				// Session teardown may already have closed the stream.
			}
			finished = true;
			checkExit();
		},
		async wait() {
			await done;
			if (failure) throw failure;
		},
	};
}
