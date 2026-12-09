import {
	IdleStreamWarning,
	isStreamCapRefusal,
} from "../../shared/stream-idle.js";
import { sessionLog } from "../client/client-log.js";
import type { WasmTransportManager } from "../manager/manager.js";
import type { WasmSession } from "./session.js";
import type { WasmStream } from "./stream.js";

/**
 * A wasm session's idle streams (`limits.streamIdleWarningMs`): the
 * `streamsIdle` metric over the streams the application holds, and the one
 * warning the session gives when it reaches a stream cap while some of them
 * are idle. The warning goes to the client's `connectWasm` `log`, or to a
 * server's `log` as a `streams_idle` event.
 */
export class WasmSessionIdle {
	readonly #warning: IdleStreamWarning;

	constructor(
		private readonly mgr: WasmTransportManager,
		private readonly session: WasmSession,
	) {
		this.#warning = new IdleStreamWarning(
			this.#thresholdMs,
			() => this.count(),
			(msg) => this.#emit(msg),
		);
	}

	get #thresholdMs(): number {
		return this.mgr.options.limits.streamIdleWarningMs;
	}

	/** Active streams the application has not used for the threshold. */
	count(): number {
		const thresholdMs = this.#thresholdMs;
		if (thresholdMs === 0 || this.session.isClosingOrClosed) return 0;
		const { conn, sessionId } = this.session;
		return this.mgr.streamRegistry.idleCount(conn, sessionId, thresholdMs);
	}

	/** Open a stream for the application; see {@link handOut}. */
	open(bidi: boolean, retry: boolean): WasmStream {
		let stream: WasmStream;
		try {
			stream = this.mgr.openStream(this.session, bidi, retry);
		} catch (err) {
			if (isStreamCapRefusal(err)) this.#warning.capReached();
			throw err;
		}
		this.handOut(stream);
		return stream;
	}

	/**
	 * `stream` was handed to the application: from now on it counts, and
	 * when it takes the session to its cap for that kind the warning may fire.
	 */
	handOut(stream: WasmStream): void {
		stream._activity.touch();
		if (!this.#warning.armed) return;
		const { limits } = this.mgr.options;
		const cap = stream.bidi
			? limits.maxStreamsPerSessionBidi
			: limits.maxStreamsPerSessionUni;
		const { conn, sessionId } = this.session;
		if (
			this.mgr.streamRegistry.activeCount(conn, sessionId, stream.bidi) >= cap
		) {
			this.#warning.capReached();
		}
	}

	#emit(msg: string): void {
		const clientLog = sessionLog(this.session);
		if (clientLog) {
			clientLog.streamsIdle(msg);
			return;
		}
		if (!this.mgr.isServer) return;
		const peer = this.session.peer;
		this.mgr.emitLog(
			"streams_idle",
			{ level: "warn", msg },
			{
				sessionId: String(this.session.sessionId),
				peerIp: peer.ip,
				peerPort: peer.port,
			},
		);
	}
}
