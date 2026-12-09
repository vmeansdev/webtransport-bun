/**
 * The end-of-half signals of one wasm stream: the peer's reset, the peer's
 * STOP_SENDING and the end of the stream's session. Each has one consumer; a
 * signal raised before that consumer subscribed is parked and replayed on
 * subscribe, so a late consumer still observes it.
 */
export class StreamSignals {
	private resetCb: ((code: number) => void) | null = null;
	/** Reset surfaced before a consumer subscribed; replayed by onReset. */
	private pendingResetCode: number | null = null;
	private stoppedCb: ((code: number) => void) | null = null;
	private sessionEndedCb: (() => void) | null = null;
	/** The session ended under a live recv half before anyone subscribed. */
	private sessionEndPending = false;
	/** Set when the peer STOP_SENDINGs our send half: writes will fail. */
	stopCode: number | null;

	constructor() {
		this.stopCode = null;
	}

	onReset(cb: (code: number) => void): void {
		this.resetCb = cb;
		// A reset surfaced before subscription (e.g. a recv-budget overflow on a
		// stream nobody was reading yet) must not strand a later consumer.
		if (this.pendingResetCode !== null) {
			const code = this.pendingResetCode;
			this.pendingResetCode = null;
			cb(code);
		}
	}

	onStopped(cb: (code: number) => void): void {
		this.stoppedCb = cb;
		if (this.stopCode !== null) cb(this.stopCode);
	}

	onSessionEnded(cb: () => void): void {
		this.sessionEndedCb = cb;
		if (this.sessionEndPending) {
			this.sessionEndPending = false;
			cb();
		}
	}

	/** Deliver a reset now, or park it for the eventual onReset subscriber. */
	reset(code: number): void {
		if (this.resetCb) this.resetCb(code);
		else this.pendingResetCode = code;
	}

	/** The peer stopped our send half; only its first code is reported. */
	stopped(code: number): void {
		if (this.stopCode !== null) return;
		this.stopCode = code;
		this.stoppedCb?.(code);
	}

	/** The session ended under a live recv half. */
	sessionEnded(): void {
		if (this.sessionEndedCb) this.sessionEndedCb();
		else this.sessionEndPending = true;
	}
}
