import type { WasmEndpoint } from "../endpoint/endpoint.js";
import { E_SESSION_CLOSED } from "../../shared/errors.js";
import { sessionLog } from "../client/client-log.js";
import { wasmOperationError } from "../options-defaults.js";
import type { WasmSession } from "../session/session.js";
import type { WasmStream } from "../session/stream.js";

/** Live streams of one endpoint, plus the session each belongs to. */
export class ManagerStreamRegistry {
	readonly streams = new Map<number, WasmStream>();
	readonly owners = new Map<number, { conn: number; sessionId: bigint }>();

	constructor(
		private readonly host: { readonly endpoint: WasmEndpoint },
		private readonly createStream: (
			conn: number,
			handle: number,
			bidi: boolean,
			incoming: boolean,
			session: WasmSession,
		) => WasmStream,
	) {}

	open(session: WasmSession, bidi: boolean, retry = false): WasmStream {
		const handle = this.host.endpoint.openStream(
			session.conn,
			session.sessionId,
			bidi,
			retry,
		);
		if (handle < 0) {
			const detail = this.host.endpoint.takeLastError();
			if (!retry && /^E_LIMIT_EXCEEDED: maxStreamsPerSession/.test(detail)) {
				sessionLog(session)?.streamLimit(bidi);
			}
			throw wasmOperationError(
				detail,
				E_SESSION_CLOSED,
				"openStream failed because the session is unavailable",
			);
		}
		return this.track(
			this.createStream(session.conn, handle, bidi, false, session),
			handle,
			session.sessionId,
		);
	}

	/** Register a stream the peer opened on an established session. */
	accept(
		conn: number,
		sessionId: bigint,
		handle: number,
		bidi: boolean,
		session: WasmSession,
	): WasmStream {
		return this.track(
			this.createStream(conn, handle, bidi, true, session),
			handle,
			sessionId,
		);
	}

	release(handle: number): void {
		this.streams.delete(handle);
		this.owners.delete(handle);
	}

	/** Live streams of one session, of one kind when `bidi` is given. */
	activeCount(conn: number, sessionId: bigint, bidi?: boolean): number {
		let count = 0;
		for (const stream of this.sessionStreams(conn, sessionId)) {
			if (bidi === undefined || stream.bidi === bidi) count += 1;
		}
		return count;
	}

	/** Live streams of one session the application has left unused for `thresholdMs`. */
	idleCount(conn: number, sessionId: bigint, thresholdMs: number): number {
		const now = performance.now();
		let count = 0;
		for (const stream of this.sessionStreams(conn, sessionId)) {
			if (stream._activity.idle(now, thresholdMs)) count += 1;
		}
		return count;
	}

	private *sessionStreams(conn: number, sessionId: bigint) {
		for (const [handle, owner] of this.owners) {
			if (owner.conn !== conn || owner.sessionId !== sessionId) continue;
			const stream = this.streams.get(handle);
			if (stream) yield stream;
		}
	}

	private track(
		stream: WasmStream,
		handle: number,
		sessionId: bigint,
	): WasmStream {
		this.streams.set(handle, stream);
		this.owners.set(handle, { conn: stream.conn, sessionId });
		return stream;
	}
}
