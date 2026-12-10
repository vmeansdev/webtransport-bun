import {
	E_STREAM_RESET,
	sendResetCode,
	WebTransportError,
} from "../../shared/errors.js";
import { sessionEndedError } from "../options-defaults.js";
import { stoppedError } from "./stream-write.js";

/**
 * How a wasm stream's send half ends. `finish()` FINs it and settles once the
 * peer acknowledged the FIN, as native does; the peer's STOP_SENDING, a reset
 * or the end of the session settles it instead. Until one of those the half
 * is live and the stream keeps its slot.
 */
export class SendHalf {
	/** The write failure that reset the half, if one did. */
	private writeError: unknown = null;
	private stopCode: number | null = null;
	private locallyReset = false;
	private finishing: Promise<void> | null = null;
	private settle: {
		resolve: () => void;
		reject: (error: unknown) => void;
	} | null = null;

	/** `done` from the start when the stream has no send half (a peer-opened uni). */
	constructor(public done: boolean) {}

	/**
	 * Run a write. A failure ends the half as on native: it is reset with
	 * `sendResetCode` and later writes fail with the same error. Nothing is
	 * reset for a refused chunk, nor for a write after finish() (the FIN it
	 * follows stands), after the half ended or after the session ended.
	 */
	async write(
		sessionEnded: () => boolean,
		run: () => Promise<void>,
		reset: (code: number) => void,
	): Promise<void> {
		if (this.writeError && !sessionEnded()) throw this.writeError;
		try {
			await run();
		} catch (error) {
			const live = !this.done && !this.finishing && !sessionEnded();
			if (live && !(error instanceof TypeError)) {
				this.writeError = error;
				reset(sendResetCode(error));
			}
			throw error;
		}
	}

	/**
	 * The promise always carries a handler, so a caller that ignores it raises
	 * no unhandled rejection; a second call returns the same promise.
	 */
	finish(sessionEnded: boolean, sendFin: () => void): Promise<void> {
		if (this.finishing) return this.finishing;
		this.finishing = new Promise<void>((resolve, reject) => {
			this.settle = { resolve, reject };
		});
		this.finishing.catch(() => {});
		if (sessionEnded) {
			this.settle?.reject(sessionEndedError());
		} else if (this.done) {
			const error = this.endError();
			if (error) this.settle?.reject(error);
			else this.settle?.resolve();
		} else {
			sendFin();
		}
		return this.finishing;
	}

	/** The peer acknowledged every byte and the FIN. */
	acked(): void {
		this.done = true;
		this.settle?.resolve();
	}

	stopped(code: number): void {
		this.stopCode ??= code;
		this.done = true;
		this.settle?.reject(stoppedError(code));
	}

	reset(): void {
		if (!this.done) this.locallyReset = true;
		this.done = true;
		this.settle?.reject(this.endError());
	}

	sessionEnded(): void {
		this.done = true;
		this.settle?.reject(sessionEndedError());
	}

	/** Why the half ended other than by an acknowledged FIN; null if it did not. */
	private endError(): unknown {
		if (this.writeError) return this.writeError;
		if (this.stopCode !== null) return stoppedError(this.stopCode);
		if (!this.locallyReset) return null;
		return new WebTransportError(
			E_STREAM_RESET,
			`${E_STREAM_RESET}: the stream was reset`,
		);
	}
}
