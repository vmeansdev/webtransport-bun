import { toUint8Array } from "../../shared/buffer-source.js";
import {
	checkStreamErrorCode,
	E_SESSION_CLOSED,
	teardownStreamErrorCode,
	WebTransportError,
} from "../../shared/errors.js";
import {
	endSessionWriters,
	sessionWritable,
} from "../../shared/session-writable.js";
import { StreamActivity } from "../../shared/stream-idle.js";
import type { ErrorCode } from "../../shared/types.js";
import {
	openReadSinkOnNativeHandle,
	type SinkCapableNativeHandle,
	type StreamSinkHandle as StreamSinkHandleType,
	type StreamSinkOptions as StreamSinkOptionsType,
} from "../../sink/sink.js";
import type { NativeBidiStreamHandle } from "../addon-types.js";
import { toWebTransportError } from "../error-helpers.js";
import type { NativeReadableOwner } from "../recv/native-readable.js";
import { endsWithSession, streamError } from "./stream-common.js";
import { unwrapNative, isPeerStreamReset } from "../native-failure.js";

/** @internal */
export type ServerStreamResource = {
	/** When the application last used the stream (`streamsIdle`). */
	readonly activity: StreamActivity;
	dispose(): void;
	/** The session ended: release the handle; the readable errors with
	 * E_SESSION_CLOSED instead of closing as if the peer had finished, unless
	 * a read was waiting: it then reads on to its end first, and the handle
	 * is released after that. The stream's own wire teardown waits for
	 * `wireAfter` (the session's closed promise), so it never races ahead of
	 * the session close. */
	endWithSession(wireAfter?: Promise<unknown>): void;
	reset(code?: number): void;
	stopSending(code?: number): void;
};

/**
 * A native server stream as a W3C pair with independent halves: an accepted
 * or opened bidi stream, or (with the readable already done) the send half of
 * an opened unidirectional stream.
 *
 * @internal
 */
export class ServerBidiResource implements ServerStreamResource {
	handle: NativeBidiStreamHandle | null;
	disposed = false;
	/** Set when the session ended before this stream finished by itself. */
	sessionEnded = false;
	/** The session ended with a read waiting: the readable reads on to its
	 * end, then the stream is released after `wireAfter`. */
	draining: { wireAfter?: Promise<unknown> } | null = null;
	/** The read failure that ended both halves; later writes fail with it.
	 * A peer reset ends the readable alone. */
	terminalError: WebTransportError | null = null;
	/** Defer teardown until session close to avoid sending code 0 first. */
	sessionGone = false;
	readableDone = false;
	writableDone = false;
	/** True once the W3C readable began reading the handle (its first direct
	 * pull, or its read-group feeder starting) — a sink cannot open after that. */
	didRead = false;
	private writableStream: WritableStream<Uint8Array> | null = null;
	readonly activity = new StreamActivity();
	readonly onDisposed: (resource: ServerStreamResource) => void;

	constructor(
		nativeStream: NativeBidiStreamHandle,
		onDisposed: (resource: ServerStreamResource) => void,
	) {
		this.handle = nativeStream;
		this.onDisposed = onDisposed;
	}

	getWritable(): WritableStream<Uint8Array> {
		const ended = this.sessionEnded;
		this.writableStream ??= sessionWritable(this, ended, false, this);
		return this.writableStream;
	}

	release(abort: boolean, code = 0, wireAfter?: Promise<unknown>): void {
		if (this.disposed) return;
		this.disposed = true;
		const current = this.handle;
		this.handle = null;
		const teardown = () => {
			if (!current) return;
			if (abort) {
				try {
					current.stopSending?.(code);
				} catch {
					// Session teardown may already have closed the stream.
				}
				try {
					current.reset?.(code);
				} catch {
					// Session teardown may already have closed the stream.
				}
			}
			try {
				current.dispose?.();
			} catch {
				// Resource disposal is best-effort during stream teardown.
			}
		};
		if (wireAfter) wireAfter.then(teardown, teardown);
		else teardown();
		this.onDisposed(this);
		// A group-fed readable detaches from the pump and settles.
		this.readOwner.released?.();
	}

	endWithSession(wireAfter?: Promise<unknown>): void {
		if (this.disposed || this.sessionEnded) return;
		this.sessionEnded = true;
		endSessionWriters(this);
		if (this.readOwner.released?.()) {
			this.sessionGone = true;
			this.draining = { wireAfter };
		} else {
			this.release(true, 0, wireAfter);
		}
	}

	/** The drain ended: release the stream as its session's end would have. */
	private drained(): void {
		const draining = this.draining;
		if (!draining) return;
		this.draining = null;
		this.release(true, 0, draining.wireAfter);
	}

	dispose(): void {
		if (this.draining) this.drained();
		else this.release(true);
	}

	reset(code?: number): void {
		const resetCode = checkStreamErrorCode(code);
		this.activity.touch();
		if (this.draining) this.drained();
		else this.release(true, resetCode);
	}

	stopSending(code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		this.activity.touch();
		if (this.sessionEnded) return;
		try {
			this.handle?.stopSending?.(stopCode);
		} catch {
			// Session teardown may already have closed the stream.
		}
	}

	/** The readable half's view of this resource (see native-readable.ts). */
	readonly readOwner: NativeReadableOwner = {
		current: () => (this.disposed ? null : this.handle),
		releasedError: () =>
			this.sessionEnded
				? new WebTransportError(E_SESSION_CLOSED as ErrorCode)
				: undefined,
		onRead: () => {
			this.didRead = true;
			this.activity.touch();
		},
		onBytes: () => this.activity.touch(),
		onPullStart: () => this.activity.engage(),
		onPullEnd: () => this.activity.disengage(),
		onEnd: () => {
			this.readableDone = true;
			this.drained();
			this.maybeRelease();
		},
		onError: (err) => {
			const mapped = toWebTransportError(err);
			this.readableDone = true;
			this.drained();
			if (isPeerStreamReset(err)) {
				this.maybeRelease();
				return mapped;
			}
			this.terminalError ??= mapped;
			if (endsWithSession(err)) this.sessionGone = true;
			else this.release(true);
			return mapped;
		},
		onCancel: (reason) => this.cancel(reason),
	};

	/** See BidiStream.openReadSink — same contract on the W3C wrapper. */
	openReadSink(opts?: StreamSinkOptionsType): StreamSinkHandleType {
		this.activity.touch();
		const current = this.handle;
		if (!current || this.disposed) throw streamError("E_STREAM_RESET");
		if (this.didRead) throw streamError("E_SINK_READ_ACTIVE");
		return this.activity.attachSink(
			openReadSinkOnNativeHandle(
				current as unknown as SinkCapableNativeHandle,
				opts,
			),
		);
	}

	cancel(reason: unknown): void {
		this.activity.touch();
		if (this.disposed) return;
		this.readableDone = true;
		// W3C half-close: canceling the readable stops only the peer's sending
		// half. The writable half must stay usable for a response.
		const { code, error } = teardownStreamErrorCode(reason);
		this.stopSending(code);
		this.drained();
		this.maybeRelease();
		if (error) throw error;
	}

	async write(chunk: Uint8Array): Promise<void> {
		this.activity.touch();
		const current = this.handle;
		if (!current || this.disposed || this.sessionGone) {
			throw (
				this.terminalError ??
				new WebTransportError(E_SESSION_CLOSED as ErrorCode)
			);
		}
		// A non-BufferSource throws before anything is sent; the QUIC stream
		// stays as it was, as on wasm (the web writable is errored either way).
		const bytes = toUint8Array(chunk);
		try {
			unwrapNative(await current.write(Buffer.from(bytes)));
		} catch (err) {
			this.failSend(current, err);
			throw toWebTransportError(err);
		}
	}

	async close(): Promise<void> {
		this.activity.touch();
		const current = this.handle;
		if (!current || this.disposed || this.sessionGone) {
			throw (
				this.terminalError ??
				new WebTransportError(E_SESSION_CLOSED as ErrorCode)
			);
		}
		try {
			const finish = current.finishWait ?? current.finish;
			if (finish) unwrapNative((await finish.call(current)) ?? null);
			this.writableDone = true;
			this.maybeRelease();
		} catch (err) {
			this.failSend(current, err);
			throw toWebTransportError(err);
		}
	}

	/** A failed write or finish resets the send half with code 0, unless the
	 * session's end failed it: the stream then ends with the session. */
	private failSend(current: NativeBidiStreamHandle, err: unknown): void {
		this.writableDone = true;
		if (endsWithSession(err)) {
			this.sessionGone = true;
			this.terminalError ??= toWebTransportError(err);
			return;
		}
		try {
			current.reset?.(0);
		} catch {
			// Session teardown may already have closed the stream.
		}
		this.maybeRelease();
	}

	abort(reason: unknown): void {
		this.activity.touch();
		if (this.disposed || this.sessionEnded) return;
		this.writableDone = true;
		// W3C half-close: aborting the writable resets only our sending half;
		// the readable half keeps delivering peer data.
		const { code, error } = teardownStreamErrorCode(reason);
		try {
			this.handle?.reset?.(code);
		} catch {
			// Session teardown may already have closed the stream.
		}
		this.maybeRelease();
		if (error) throw error;
	}

	private maybeRelease(): void {
		if (this.readableDone && this.writableDone && !this.sessionGone)
			this.release(false);
	}
}
