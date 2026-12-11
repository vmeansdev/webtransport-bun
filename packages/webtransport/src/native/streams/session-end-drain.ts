import { drainNativeIntoNode, type NodeReadStatus } from "./stream-io.js";

/**
 * A native stream's receive half that reads on after its session ended
 * (docs/SPEC.md, "Streams at session end"): a read was waiting as the session
 * ended, so the stream keeps reading what the transport received, to the
 * peer's FIN or a failed read. The session disposes the native handle only
 * once `start()`'s promise settled.
 */
export class SessionEndDrain {
	#done: Promise<void> | undefined;
	#finish: (() => void) | undefined;
	#nodeRead: Promise<NodeReadStatus> | undefined;

	get active(): boolean {
		return this.#finish !== undefined;
	}

	start(): Promise<void> {
		this.#done ??= new Promise<void>((resolve) => {
			this.#finish = resolve;
		});
		return this.#done;
	}

	finish(): void {
		const finish = this.#finish;
		this.#finish = undefined;
		finish?.();
	}

	/** Remember a Node read until it is answered. */
	trackNodeRead(read: Promise<NodeReadStatus>): void {
		this.#nodeRead = read;
		void read.then(() => {
			if (this.#nodeRead === read) this.#nodeRead = undefined;
		});
	}

	/**
	 * The session ended under a Node reader: with a read in flight, read on
	 * with `read` until the stream's end; undefined when none was waiting.
	 */
	drainNode(read: () => Promise<NodeReadStatus>): Promise<void> | undefined {
		const inFlight = this.#nodeRead;
		if (!inFlight) return undefined;
		const done = this.start();
		void drainNativeIntoNode(inFlight, read).finally(() => this.finish());
		return done;
	}
}
