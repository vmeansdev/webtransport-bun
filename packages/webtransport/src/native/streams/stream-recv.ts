import { Readable, type ReadableOptions } from "node:stream";
import {
	checkStreamErrorCode,
	teardownStreamErrorCode,
} from "../../shared/errors.js";
import { StreamActivity } from "../../shared/stream-idle.js";
import type { StreamSinkHandle, StreamSinkOptions } from "../../sink/sink.js";
import type { NativeReadableOwner } from "../recv/native-readable.js";
import { discardUnread } from "./discard-unread.js";
import { SessionEndDrain } from "./session-end-drain.js";
import {
	DEFAULT_STRICT_STREAM_ERRORS,
	type DirectReadMapping,
	endsWithSession,
	type SessionEndable,
	type StopSendable,
	type StreamHandleId,
	sessionClosedError,
	WT_DIRECT_READ_OWNER,
	WT_ENDED_WITH_SESSION,
	WT_SESSION_END,
	WT_STOP_SENDING,
} from "./stream-common.js";
import {
	openNodeReadSink,
	readNativeIntoNode,
	reportUnhandledStreamErrors,
} from "./stream-io.js";

export interface RecvStreamOptions extends ReadableOptions {
	handleId: StreamHandleId;
	/** The addon's stream handle; opaque, set only by this package. */
	nativeHandle?: unknown;
	strictStreamErrors?: boolean;
}

export class RecvStream
	extends Readable
	implements StopSendable, SessionEndable
{
	#nativeHandle: any;
	#destroyed = false;
	#sessionEnded = false;
	/** The direct web readable's owner; released at session end. */
	#direct: NativeReadableOwner | null = null;
	/** A direct web readable began reading the handle (sink exclusivity). */
	#directReadStarted = false;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;
	readonly #activity = new StreamActivity(this);
	readonly #drain = new SessionEndDrain();

	constructor(opts: RecvStreamOptions) {
		super({
			...opts,
			autoDestroy: true,
			highWaterMark: opts.highWaterMark ?? 256 * 1024,
		});
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		reportUnhandledStreamErrors(
			this,
			"unidirectional recv stream",
			this.#strictStreamErrors,
		);
	}

	/**
	 * Hand the stream to a direct web readable. EOF destroys cleanly (what
	 * autoDestroy did after "end"); a failed read sends STOP_SENDING(0) and
	 * destroys (what `destroy(err)` did, without a Node "error" event the web
	 * stream already carries), unless the session's end failed it, when the
	 * stream ends with the session; a cancel stops sending with the reason's
	 * code and destroys.
	 */
	[WT_DIRECT_READ_OWNER](
		mapping: DirectReadMapping,
	): NativeReadableOwner | null {
		if (this.#direct || !this.#nativeHandle || this.#destroyed) return null;
		this.#direct = {
			current: () =>
				this.#destroyed || (this.#sessionEnded && !this.#drain.active)
					? null
					: this.#nativeHandle,
			releasedError: () =>
				this.#sessionEnded ? mapping.toError(sessionClosedError()) : undefined,
			onRead: () => {
				this.#directReadStarted = true;
			},
			onEnd: () => {
				if (!this.destroyed) this.destroy();
			},
			onError: (err) => {
				const mapped = mapping.toError(err);
				if (endsWithSession(err)) {
					this[WT_SESSION_END]();
				} else {
					try {
						this.#nativeHandle?.stopSending?.(0);
					} catch {
						// Session teardown may already have closed the native stream.
					}
				}
				if (!this.destroyed) this.destroy();
				return mapped;
			},
			onCancel: (reason) => {
				const { code, error } = teardownStreamErrorCode(reason);
				this[WT_STOP_SENDING](code);
				if (!this.destroyed) this.destroy();
				if (error) throw error;
			},
		};
		return this.#direct;
	}

	override _read(_size: number): void {
		this.#activity.touch();
		// The web readable or the drain owns the stream; see BidiStream._read.
		if (this.#direct || this.#drain.active) return;
		this.#drain.trackNodeRead(this.#readNode());
	}

	#readNode() {
		return readNativeIntoNode(this, this.#nativeHandle, {
			sessionEnded: () => this.#sessionEnded && !this.#drain.active,
			destroyed: () => this.#destroyed,
			endWithSession: () => this[WT_SESSION_END](),
		});
	}

	/** See BidiStream's WT_SESSION_END: same rule for the receive half alone. */
	[WT_SESSION_END](): Promise<void> | undefined {
		if (this.#sessionEnded || this.#destroyed || this.readableEnded)
			return undefined;
		this.#sessionEnded = true;
		if (this.#direct)
			return this.#direct.released?.() ? this.#drain.start() : undefined;
		const drained = this.#drain.drainNode(() => this.#readNode());
		if (!drained && this.readableLength > 0) discardUnread(this);
		return drained;
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		this.#drain.finish();
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
			// Ended with its session: the session disposes the handle once the
			// connection has closed. Disposing it now would stop the unread
			// half with code 0 on the still-open connection. An E_SESSION_CLOSED
			// passed in from elsewhere (pipeline() relaying another session's
			// end) is not this session's end and aborts like any other error.
			if (!this.#sessionEnded) {
				if (error) {
					try {
						nativeHandle?.stopSending?.(0);
					} catch (err) {
						const msg = err instanceof Error ? err.message : String(err);
						console.warn(
							`[webtransport] unidirectional recv stream stopSending on destroy failed: ${msg}`,
						);
					}
				}
				try {
					nativeHandle?.dispose?.();
				} catch {
					// Resource disposal is best-effort during stream teardown.
				}
			}
			this.#nativeHandle = null;
		}
		callback(error);
	}

	[WT_ENDED_WITH_SESSION](): boolean {
		return this.#sessionEnded;
	}

	[WT_STOP_SENDING](code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		this.#activity.touch();
		if (!this.#sessionEnded) this.#nativeHandle?.stopSending(stopCode);
	}

	/**
	 * Hand this stream to a native sink (RFC_STREAM_SINK): a native task
	 * drains it into the returned SharedArrayBuffer ring for a Worker-side
	 * SinkReader, off the JS event loop. One-way: facade reads error with
	 * E_SINK_ACTIVE afterwards. Throws E_SINK_READ_ACTIVE once facade
	 * reading started.
	 *
	 * @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	openReadSink(opts?: StreamSinkOptions): StreamSinkHandle {
		this.#activity.touch();
		return openNodeReadSink(
			this,
			this.#nativeHandle,
			this.#destroyed,
			this.#directReadStarted,
			opts,
		);
	}
}
