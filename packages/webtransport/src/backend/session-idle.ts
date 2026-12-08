import type { WasmTransportManager } from "./manager.js";
import type { WasmSession } from "./session.js";
import type { WasmStream } from "./stream.js";

/**
 * A wasm session's idle streams (`limits.streamIdleWarningMs`): the
 * `streamsIdle` metric over the streams the application holds.
 */
export class WasmSessionIdle {
	constructor(
		private readonly mgr: WasmTransportManager,
		private readonly session: WasmSession,
	) {}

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
		const stream = this.mgr.openStream(this.session, bidi, retry);
		this.handOut(stream);
		return stream;
	}

	/** `stream` was handed to the application: from now on it counts. */
	handOut(stream: WasmStream): void {
		stream._activity.touch();
	}
}
