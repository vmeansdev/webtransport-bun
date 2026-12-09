import {
	SERVER_CLOSING_CLOSE_CODE,
	SERVER_CLOSING_CLOSE_REASON,
} from "./server-close.js";
import type { CloseInfo } from "../../shared/types.js";
import type { NativeAddon, NativeServerSessionEvent } from "../addon-types.js";
import { NativeServerSession } from "../session/server-session.js";
import type { SessionIdleOptions } from "../session/session-idle.js";
import type { LogEvent } from "../types/types-limits.js";
import type { ServerOptions } from "../types/types-server-options.js";

/** @internal */
export interface ServerDispatchState {
	// Set the moment close() starts (before the native close), so a session
	// event that is already queued in the TSFN batcher cannot reach user code.
	closing: boolean;
	closedResolvers: Map<string, (info: CloseInfo) => void>;
	activeOnSessionCallbacks: number;
	onSessionDrainResolve: (() => void) | null;
}

/** @internal */
export interface ServerSessionDispatcherContext {
	native: NativeAddon;
	opts: ServerOptions;
	backpressureTimeoutMs: number;
	/** Every session's idle-stream metric and warning. */
	idle: SessionIdleOptions;
	emitUserLog: (event: LogEvent) => void;
	state: ServerDispatchState;
}

/** @internal */
export function createServerDispatchState(): ServerDispatchState {
	return {
		closing: false,
		closedResolvers: new Map<string, (info: CloseInfo) => void>(),
		activeOnSessionCallbacks: 0,
		onSessionDrainResolve: null,
	};
}

/** @internal */
export function createServerSessionDispatcher(
	ctx: ServerSessionDispatcherContext,
): (events: NativeServerSessionEvent[]) => void {
	const { native, opts, backpressureTimeoutMs, idle, emitUserLog, state } = ctx;
	const closeLateAcceptedSession = (
		id: string,
		peerIp: string,
		peerPort: number,
	): void => {
		try {
			new native.SessionHandle(id, peerIp, peerPort).close(
				SERVER_CLOSING_CLOSE_CODE,
				SERVER_CLOSING_CLOSE_REASON,
			);
		} catch {
			// The native close already tore this session down; nothing is
			// owed to anyone.
		}
	};
	const onSessionEvents = (events: NativeServerSessionEvent[]): void => {
		for (const evt of events) {
			if (
				evt.name === "session" &&
				evt.id != null &&
				evt.peerIp != null &&
				evt.peerPort != null
			) {
				if (state.closing) {
					// Accepted natively but delivered after close() began: the
					// TSFN batcher can flush an accept queued before the close.
					// It must not reach onSession (no callback after close) and
					// must not register a `closed` resolver the close sweep has
					// already run past. Close it on the wire with the same pair
					// every other session of a closing server gets.
					closeLateAcceptedSession(evt.id, evt.peerIp, evt.peerPort);
					continue;
				}
				let closedResolve!: (info: CloseInfo) => void;
				const closedPromise = new Promise<CloseInfo>((resolve) => {
					closedResolve = resolve;
				});
				state.closedResolvers.set(evt.id, closedResolve);
				const nativeSession = new native.SessionHandle(
					evt.id,
					evt.peerIp,
					evt.peerPort,
				);
				const session = new NativeServerSession(
					nativeSession,
					closedPromise,
					backpressureTimeoutMs,
					idle,
				);
				state.activeOnSessionCallbacks++;
				let maybePromise: void | Promise<void>;
				try {
					maybePromise = opts.onSession(session);
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					session.close({
						code: 0,
						reason: `onSession callback threw: ${msg}`,
					});
					emitUserLog({
						level: "error",
						msg: `E_INVALID_ARGUMENT: onSession callback threw: ${msg}`,
						sessionId: evt.id,
						peerIp: evt.peerIp,
						peerPort: evt.peerPort,
					});
					onSessionCallbackDone();
					continue;
				}
				if (maybePromise && typeof maybePromise.then === "function") {
					maybePromise.then(onSessionCallbackDone, (err) => {
						const msg = err instanceof Error ? err.message : String(err);
						session.close({
							code: 0,
							reason: `onSession callback rejected: ${msg}`,
						});
						emitUserLog({
							level: "error",
							msg: `E_INVALID_ARGUMENT: onSession callback rejected: ${msg}`,
							sessionId: evt.id,
							peerIp: evt.peerIp,
							peerPort: evt.peerPort,
						});
						onSessionCallbackDone();
					});
				} else {
					onSessionCallbackDone();
				}
			} else if (evt.name === "session_closed" && evt.id != null) {
				const resolve = state.closedResolvers.get(evt.id);
				state.closedResolvers.delete(evt.id);
				if (resolve) resolve({ code: evt.code, reason: evt.reason });
			}
		}
	};

	function onSessionCallbackDone() {
		state.activeOnSessionCallbacks--;
		if (state.activeOnSessionCallbacks <= 0 && state.onSessionDrainResolve) {
			state.onSessionDrainResolve();
			state.onSessionDrainResolve = null;
		}
	}
	return onSessionEvents;
}
