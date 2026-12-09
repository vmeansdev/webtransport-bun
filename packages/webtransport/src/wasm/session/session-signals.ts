import { normalizeCloseInfo } from "../../shared/options/close-info.js";
import { E_SESSION_CLOSED } from "../../shared/errors.js";
import type { WtCloseInfo } from "../../shared/shared.js";
import { wasmOperationError } from "../options-defaults.js";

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

/**
 * Settle `closed` (and `ready`, if still pending) for a session whose
 * connection ended with `info`. A session that never got established rejects
 * both with E_SESSION_CLOSED (or the engine's `errorDetail`); an established
 * one resolves `closed`, where what was asked for locally wins and an absent
 * code or reason reads 0 and "", as on native.
 */
export function settleSessionClosed(
	signals: SessionSignals,
	established: boolean,
	info: WtCloseInfo,
	localCloseInfo: WtCloseInfo | null,
	errorDetail: string,
): void {
	if (!established) {
		const error = wasmOperationError(
			errorDetail ||
				`${E_SESSION_CLOSED}: connection closed before session established (code ${info.code ?? 0})`,
			E_SESSION_CLOSED,
			"connection closed before session established",
		);
		signals.rejectReady(error);
		signals.rejectClosed(error);
		return;
	}
	signals.resolveClosed(normalizeCloseInfo(localCloseInfo ?? undefined, info));
}
