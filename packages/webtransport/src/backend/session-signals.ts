import type { WtCloseInfo } from "../shared.js";

/** A session's `ready`, `closed` and `draining` promises with their settlers. */
export type SessionSignals = {
	ready: Promise<void>;
	closed: Promise<WtCloseInfo>;
	draining: Promise<void>;
	resolveReady: () => void;
	rejectReady: (err: Error) => void;
	resolveClosed: (info: WtCloseInfo) => void;
	rejectClosed: (err: Error) => void;
	resolveDraining: () => void;
};

export function createSessionSignals(): SessionSignals {
	const signals = {} as SessionSignals;
	signals.ready = new Promise((res, rej) => {
		signals.resolveReady = res;
		signals.rejectReady = rej;
	});
	// A failed connect rejects `ready`; fire-and-forget consumers that only
	// use `closed` must not die of an unhandled rejection.
	signals.ready.catch(() => {});
	signals.closed = new Promise((res, rej) => {
		signals.resolveClosed = res;
		signals.rejectClosed = rej;
	});
	signals.closed.catch(() => {});
	signals.draining = new Promise((res) => {
		signals.resolveDraining = res;
	});
	return signals;
}
