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
	/** The FIN went out; writes from then on fail without a reset. */
	private finSent = false;
	/** Writes started before finish() and not settled yet. */
	private writing = 0;
	/** The FIN finish() holds back until those writes settle. */
	private heldFin: (() => void) | null = null;
	private settle: {
		resolve: () => void;
		reject: (error: unknown) => void;
	} | null = null;

	done: boolean;

	/** `receiveOnly` for a stream with no send half (a peer-opened uni). */
	constructor(private readonly receiveOnly: boolean) {
		this.done = receiveOnly;
	}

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
		if (this.heldFin) throw finishedError();
		this.writing++;
		try {
			await run();
		} catch (error) {
			const live = !this.done && !this.finSent && !sessionEnded();
			if (live && !(error instanceof TypeError)) {
				this.writeError = error;
				reset(sendResetCode(error));
			}
			throw error;
		} finally {
			this.writing--;
			this.releaseHeldFin();
		}
	}

	/**
	 * FIN the half once every write started before this call has settled, so
	 * the FIN follows their bytes; one that fails resets the half and this
	 * rejects with its error. The promise always carries a handler, so a
	 * caller that ignores it raises no unhandled rejection; a second call
	 * returns the same promise.
	 */
	finish(sessionEnded: boolean, sendFin: () => void): Promise<void> {
		if (this.finishing) return this.finishing;
		this.finishing = new Promise<void>((resolve, reject) => {
			this.settle = { resolve, reject };
		});
		this.finishing.catch(() => {});
		if (sessionEnded) {
			this.settle?.reject(sessionEndedError());
		} else if (this.receiveOnly) {
			// As writeAll() fails there: there is no FIN to send.
			this.settle?.reject(
				new WebTransportError(
					E_STREAM_RESET,
					`${E_STREAM_RESET}: the stream has no send half`,
				),
			);
		} else if (this.done) {
			const error = this.endError();
			if (error) this.settle?.reject(error);
			else this.settle?.resolve();
		} else if (this.writing > 0) {
			this.heldFin = sendFin;
		} else {
			this.submitFin(sendFin);
		}
		return this.finishing;
	}

	private releaseHeldFin(): void {
		const sendFin = this.heldFin;
		if (!sendFin || this.writing > 0) return;
		this.heldFin = null;
		if (this.done) return;
		this.submitFin(sendFin);
	}

	private submitFin(sendFin: () => void): void {
		// Submission can throw after the engine accepted FIN. Settle the
		// existing promise without retrying or claiming acknowledgement.
		this.finSent = true;
		try {
			sendFin();
		} catch (error) {
			this.settle?.reject(error);
		}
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

/** A write after finish() whose FIN still waits for earlier writes. */
function finishedError(): WebTransportError {
	return new WebTransportError(
		E_STREAM_RESET,
		`${E_STREAM_RESET}: write after finish()`,
	);
}
