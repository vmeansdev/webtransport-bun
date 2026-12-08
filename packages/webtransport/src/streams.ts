/**
 * Node stream wrappers for WebTransport QUIC streams.
 *
 * All bidi streams are exposed as Duplex.
 * Outgoing uni streams are Writable, incoming uni streams are Readable.
 *
 * Stream control extensions (reset / stopSending) are attached via symbols
 * to avoid name collisions with Node stream methods.
 */

import type {
	DuplexOptions,
	ReadableOptions,
	WritableOptions,
} from "node:stream";
import { Duplex, Readable, Writable } from "node:stream";
import {
	checkStreamErrorCode,
	E_SESSION_CLOSED,
	isPeerStreamReset,
	peerStreamErrorCode,
	teardownStreamErrorCode,
	WebTransportError,
} from "./errors.js";
import type { NativeReadableOwner } from "./native-readable.js";
import {
	openReadSinkOnNativeHandle,
	type StreamSinkHandle,
	type StreamSinkOptions,
} from "./sink.js";
import { readStreamChunk } from "./stream-chunk-batch.js";
import type { ErrorCode } from "./types.js";

/**
 * Symbol to call stream reset (abort receiving). Use on BidiStream, SendStream, RecvStream.
 * @example `(stream as Resettable)[WT_RESET](code)`
 */
export const WT_RESET: unique symbol = Symbol("WT_RESET");
/**
 * Symbol to send stopSending (abort sending). Use on BidiStream, RecvStream.
 * @example `(stream as StopSendable)[WT_STOP_SENDING](code)`
 */
export const WT_STOP_SENDING: unique symbol = Symbol("WT_STOP_SENDING");

/**
 * Internal: hands the native receive handle to a direct web readable (see
 * native-readable.ts) while the Node stream keeps owning its lifecycle. Once
 * taken, the Node readable side is never read; a second call returns null.
 */
export const WT_DIRECT_READ_OWNER: unique symbol = Symbol(
	"WT_DIRECT_READ_OWNER",
);

/**
 * Internal: the error that ended a stream's sending half, or null. Node
 * refuses a write on a destroyed stream with `ERR_STREAM_DESTROYED` before
 * `_write` runs, so the web adapter asks for the real cause here.
 */
export const WT_WRITE_ERROR: unique symbol = Symbol("WT_WRITE_ERROR");

/**
 * Internal: abort only the sending half (RESET_STREAM), as a W3C
 * `writable.abort()` does. `WT_RESET` on a Node `Duplex` tears down both.
 */
export const WT_ABORT_SEND: unique symbol = Symbol("WT_ABORT_SEND");

/**
 * Internal: the stream's session ended. From then on every write, close and
 * read fails with E_SESSION_CLOSED and bytes received but not yet read are
 * discarded (docs/SPEC.md, "Streams at session end"). A stream whose halves
 * both ended before the session did is left alone.
 */
export const WT_SESSION_END: unique symbol = Symbol("WT_SESSION_END");

/** A stream its session ends explicitly; see {@link WT_SESSION_END}. */
export type SessionEndable = { [WT_SESSION_END](): void };

function sessionClosedError(): WebTransportError {
	return new WebTransportError(E_SESSION_CLOSED as ErrorCode);
}

/**
 * The Node streams a session handed out and that are still live, so the
 * session can end them all with {@link WT_SESSION_END} when it ends. Held
 * weakly: a stream the application drops must stay collectable, so its slot
 * is still released by garbage collection (`streamsAbandoned`). A stream
 * leaves the set once it closes; one handed out after the end is ended at once.
 */
export class SessionStreams {
	#live = new Set<WeakRef<SessionEndable>>();
	#ended = false;

	track<T extends SessionEndable & (Duplex | Writable | Readable)>(
		stream: T,
	): T {
		if (this.#ended) {
			stream[WT_SESSION_END]();
			return stream;
		}
		const ref = new WeakRef<SessionEndable>(stream);
		this.#live.add(ref);
		stream.once("close", () => this.#live.delete(ref));
		return stream;
	}

	end(): void {
		if (this.#ended) return;
		this.#ended = true;
		const live = [...this.#live];
		this.#live.clear();
		for (const ref of live) ref.deref()?.[WT_SESSION_END]();
	}
}

/** A Node stream whose sending half can be aborted on its own. */
export type SendAbortable = { [WT_ABORT_SEND](code: number): void };

/** A Node stream that remembers why its sending half ended. */
export type WriteErrorSource = { [WT_WRITE_ERROR](): Error | null };

/** What the web layer supplies so this module needs no error mapping. */
export type DirectReadMapping = {
	/** The error a failed read puts on the web stream. */
	toError(err: unknown): unknown;
	/**
	 * Whether cancelling the readable destroys the whole Node stream. A bidi
	 * stream's web pair passes `false` (W3C half-close: cancelling the readable
	 * stops only the peer's sending half, and the writable stays usable — the
	 * server-accepted streams' rule); an incoming uni stream passes `true`.
	 */
	destroyOnCancel: boolean;
};

/** A Node stream whose receive half a direct web readable can take over. */
export type DirectReadable = {
	[WT_DIRECT_READ_OWNER](
		mapping: DirectReadMapping,
	): NativeReadableOwner | null;
};

/** Stream that supports reset via WT_RESET. */
export type Resettable = { [WT_RESET](code?: number): void };
/** Stream that supports stopSending via WT_STOP_SENDING. */
export type StopSendable = { [WT_STOP_SENDING](code?: number): void };

// ---------------------------------------------------------------------------
// Internal handle type (opaque id referencing native StreamHandle)
// ---------------------------------------------------------------------------
type StreamHandleId = number;
const DEFAULT_STRICT_STREAM_ERRORS =
	process.env.WEBTRANSPORT_STRICT_STREAM_ERRORS === "1";
const SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS =
	process.env.WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS === "1";

function normalizeError(err: unknown): Error {
	return err instanceof Error ? err : new Error(String(err));
}

const STREAM_ERROR_CODE_RE = /\bE_[A-Z0-9_]+/;

/**
 * The code a failed write resets the send half with: the peer's own code when
 * it stopped us (STOP_SENDING echoes back as RESET_STREAM), else 0.
 */
function sendResetCode(err: Error): number {
	return err instanceof WebTransportError ? (err.streamErrorCode ?? 0) : 0;
}

/**
 * A stream failure that carries its stable E_* code on `.code`, as the
 * server's web streams and the open/connect paths already do. Native
 * stream calls report failures as `E_CODE[: detail]` strings.
 */
function streamError(reason: unknown): Error {
	if (reason instanceof WebTransportError) return reason;
	const message = reason instanceof Error ? reason.message : String(reason);
	const code = STREAM_ERROR_CODE_RE.exec(message)?.[0];
	if (!code) return normalizeError(reason);
	return new WebTransportError(code as ErrorCode, message, {
		cause: reason instanceof Error ? reason : undefined,
		streamErrorCode: peerStreamErrorCode(message),
	});
}

// ---------------------------------------------------------------------------
// Bidi stream (Duplex)
// ---------------------------------------------------------------------------

export interface BidiStreamOptions extends DuplexOptions {
	handleId: StreamHandleId;
	nativeHandle?: any;
	strictStreamErrors?: boolean;
}

export class BidiStream
	extends Duplex
	implements
		Resettable,
		StopSendable,
		SendAbortable,
		WriteErrorSource,
		SessionEndable
{
	private readonly _handleId: StreamHandleId;
	#nativeHandle: any;
	#destroyed = false;
	#sessionEnded = false;
	#readableEnded = false;
	#writableFinished = false;
	#nativeTerminationRequested = false;
	/** The write or finish failure that ended the send half, if any. */
	#sendError: Error | null = null;
	/** The direct read failure that destroyed the stream, if any. */
	#readError: Error | null = null;
	#directRead = false;
	/** A direct web readable began reading the handle (sink exclusivity). */
	#directReadStarted = false;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;

	constructor(opts: BidiStreamOptions) {
		super({
			...opts,
			allowHalfOpen: true,
			// autoDestroy stays false: it interferes with the separately-exposed
			// Web Readable/Writable lifecycle. Instead we free the native handle
			// explicitly once BOTH halves complete (see the end/finish listeners
			// below) — previously the handle was stranded until GC on a bidi
			// stream that completed cleanly.
			autoDestroy: false,
			readableHighWaterMark: opts.readableHighWaterMark ?? 256 * 1024,
			writableHighWaterMark: opts.writableHighWaterMark ?? 256 * 1024,
		});
		this._handleId = opts.handleId;
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		// Free the native handle when the stream completes cleanly: with
		// autoDestroy:false, a bidi stream whose readable reaches EOF and whose
		// writable finishes never runs _destroy() on its own, stranding the
		// native handle until GC. Destroy once BOTH halves are done (half-open
		// lifetimes are preserved because we wait for both events). A direct
		// web readable reports its EOF through the same path (see
		// WT_DIRECT_READ_OWNER), since Node's "end" never fires for it.
		this.once("end", () => this.#markReadableEnded());
		this.once("finish", () => {
			this.#writableFinished = true;
			this.#freeWhenBothDone();
		});
		this.on("error", (err) => {
			if (this.listenerCount("error") > 1) return;
			const e = normalizeError(err);
			if (!SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS) {
				console.warn(
					`[webtransport] unhandled bidi stream error: ${e.message}`,
				);
			}
			if (this.#strictStreamErrors)
				queueMicrotask(() => {
					throw e;
				});
		});
	}

	#markReadableEnded(): void {
		this.#readableEnded = true;
		this.#freeWhenBothDone();
	}

	#freeWhenBothDone(): void {
		if (this.#readableEnded && this.#writableFinished && !this.#destroyed) {
			this.destroy();
		}
	}

	/**
	 * A failed write or finish terminates the stream: it is destroyed with the
	 * error, which resets the send half (echoing the peer's STOP_SENDING code
	 * when that is the failure) and later writes fail with the same error.
	 * Node's own handling is insufficient here: with autoDestroy off it errors
	 * the writable without destroying it, so later writes buffer forever with
	 * their callbacks never run. The receive half goes too: a Node `Duplex`
	 * has one `destroy()`. Under a direct web readable (the W3C facade) only
	 * the send half is reset: the web writable is already errored, so Node's
	 * writable is never written again, and the readable keeps delivering.
	 */
	#failSend(err: Error): void {
		if (this.#sendError || this.#destroyed) return;
		this.#sendError = err;
		if (!this.#directRead) {
			this.destroy(err);
			return;
		}
		try {
			this.#nativeHandle?.reset?.(sendResetCode(err));
		} catch {
			// Session teardown may already have closed the native stream.
		}
		this.#writableFinished = true;
		this.#freeWhenBothDone();
	}

	/**
	 * Hand the receive half to a direct web readable. EOF frees the handle
	 * once the writable has finished too, and so does the peer's RESET_STREAM,
	 * which ends only the receive half (W3C); the writable stays usable. Any
	 * other failed read (the session ending) destroys the stream and so aborts
	 * both halves, and later writes fail with the read error (it
	 * is not re-emitted as a Node "error" event: the web stream carries it, as
	 * the async iterator's listener used to absorb it). A cancel sends
	 * STOP_SENDING and, unless the
	 * mapping asks for a full destroy, ends only the receive half: the handle
	 * is freed when the writable finishes. The Node adapter this replaces meant
	 * the same (`destroyOnReadableCancel = false`) but did not deliver it —
	 * its async iterator's `return()` destroyed the duplex anyway, so a
	 * cancelled readable took the writable with it.
	 */
	[WT_DIRECT_READ_OWNER](
		mapping: DirectReadMapping,
	): NativeReadableOwner | null {
		if (this.#directRead || !this.#nativeHandle || this.#destroyed) return null;
		this.#directRead = true;
		return {
			current: () => (this.#destroyed ? null : this.#nativeHandle),
			releasedError: () =>
				this.#sessionEnded ? sessionClosedError() : undefined,
			onRead: () => {
				this.#directReadStarted = true;
			},
			onEnd: () => this.#markReadableEnded(),
			onError: (err) => {
				const mapped = mapping.toError(err);
				if (isPeerStreamReset(err)) {
					this.#markReadableEnded();
					return mapped;
				}
				this.#readError ??= normalizeError(mapped);
				this.destroy();
				return mapped;
			},
			onCancel: (reason) => {
				const { code, error } = teardownStreamErrorCode(reason);
				this[WT_STOP_SENDING](code);
				if (mapping.destroyOnCancel) {
					if (!this.destroyed) this.destroy();
				} else {
					this.#markReadableEnded();
				}
				if (error) throw error;
			},
		};
	}

	// -- Node stream overrides -----------------------

	override _read(_size: number): void {
		// The web readable owns the receive half; the Node side stays silent
		// rather than pushing an EOF that would free the handle under it.
		if (this.#directRead) return;
		if (this.#sessionEnded) {
			this.destroy(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			this.push(null);
			return;
		}
		// One crossing, one push: batching enlarges the chunk and never turns a
		// single push into a loop, so `push() === false` still stops the reader
		// exactly where it did before.
		readStreamChunk(h)
			.then((buf: Uint8Array | string | null) => {
				if (this.#sessionEnded) {
					this.destroy(sessionClosedError());
					return;
				}
				// Never-reject sentinel: a string result IS an error code
				// (see unwrapNativeValue) — never deliverable as payload.
				if (typeof buf === "string") {
					this.destroy(streamError(buf));
					return;
				}
				if (buf && !this.#destroyed) this.push(buf);
				else this.push(null);
			})
			.catch((err: unknown) =>
				this.destroy(
					this.#sessionEnded ? sessionClosedError() : streamError(err),
				),
			);
	}

	override _write(
		chunk: Buffer,
		_encoding: BufferEncoding,
		callback: (error?: Error | null) => void,
	): void {
		const h = this.#nativeHandle;
		if (this.#sessionEnded) {
			callback(sessionClosedError());
			return;
		}
		if (this.#sendError) {
			callback(this.#sendError);
			return;
		}
		if (!h || this.#destroyed) {
			callback(streamError("E_STREAM_RESET"));
			return;
		}
		const fail = (reason: unknown): void => {
			const err = streamError(reason);
			this.#failSend(err);
			callback(err);
		};
		h.write(chunk)
			.then((code: string | null | undefined) =>
				typeof code === "string" ? fail(code) : callback(),
			)
			.catch(fail);
	}

	override _final(callback: (error?: Error | null) => void): void {
		if (this.#sessionEnded) {
			callback(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			callback();
			return;
		}
		const fail = (reason: unknown): void => {
			const err = streamError(reason);
			this.#failSend(err);
			callback(err);
		};
		try {
			const finishFn = h.finishWait ?? h.finish;
			if (typeof finishFn !== "function") {
				callback();
				return;
			}
			const ret = finishFn.call(h);
			if (ret && typeof ret.then === "function") {
				ret.then(
					(code: string | null | undefined) =>
						typeof code === "string" ? fail(code) : callback(),
					fail,
				);
				return;
			}
			callback();
		} catch (err) {
			fail(err);
		}
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
			// A forced destroy can leave a pending native read() promise holding the
			// N-API handle alive. Abort both halves unless both Node halves completed
			// cleanly, so session teardown wakes that read and releases the native
			// stream object without adding a reset to a clean FIN/finish path.
			if (
				!this.#nativeTerminationRequested &&
				(error || !this.#readableEnded || !this.#writableFinished)
			) {
				try {
					nativeHandle?.stopSending?.(0);
				} catch {
					// Session teardown may already have closed the native stream.
				}
				try {
					nativeHandle?.reset?.(
						this.#sendError ? sendResetCode(this.#sendError) : 0,
					);
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					console.warn(
						`[webtransport] bidi stream reset on destroy failed: ${msg}`,
					);
				}
			}
			try {
				nativeHandle?.dispose?.();
			} catch {
				// Resource disposal is best-effort during stream teardown.
			}
			this.#nativeHandle = null;
		}
		callback(error);
	}

	// -- Stream control extensions -------------------------------------------

	[WT_WRITE_ERROR](): Error | null {
		if (this.#sessionEnded) return sessionClosedError();
		return this.#sendError ?? this.#readError;
	}

	/**
	 * The session ended: release the native handle. A direct web readable
	 * then errors with E_SESSION_CLOSED; a Node reader gets it on its next
	 * read, or now when bytes are already buffered for it, so none of them
	 * is delivered after the session ended.
	 */
	[WT_SESSION_END](): void {
		if (this.#sessionEnded) return;
		if (this.#readableEnded && this.#writableFinished) return;
		this.#sessionEnded = true;
		if (this.#destroyed) return;
		if (this.#directRead || this.#readableEnded) {
			this.destroy();
			return;
		}
		if (this.readableLength > 0) {
			this.destroy(sessionClosedError());
			return;
		}
		const handle = this.#nativeHandle;
		this.#nativeHandle = null;
		try {
			handle?.dispose?.();
		} catch {
			// Session teardown may already have closed the native stream.
		}
	}

	/**
	 * Tear the whole stream down: STOP_SENDING and RESET_STREAM with `code`,
	 * then destroy. A Node `Duplex` has one `destroy()`, so both halves go;
	 * `WT_ABORT_SEND` (a W3C `writable.abort()`) resets the sending half alone.
	 */
	[WT_RESET](code?: number): void {
		const resetCode = checkStreamErrorCode(code);
		this.#nativeTerminationRequested = true;
		this.#nativeHandle?.stopSending?.(resetCode);
		this.#nativeHandle?.reset(resetCode);
		this.destroy();
	}

	[WT_ABORT_SEND](code: number): void {
		if (this.#destroyed || this.#writableFinished) return;
		this.#nativeHandle?.reset(code);
		this.#sendError ??= streamError("E_STREAM_RESET");
		this.#writableFinished = true;
		this.#freeWhenBothDone();
	}

	[WT_STOP_SENDING](code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		this.#nativeHandle?.stopSending(stopCode);
	}

	/**
	 * Hand this stream's readable half to a native sink (RFC_STREAM_SINK): a
	 * native task drains it into the returned SharedArrayBuffer ring for a
	 * Worker-side SinkReader, off the JS event loop. One-way: facade reads
	 * error with E_SINK_ACTIVE afterwards (which destroys this Duplex, both
	 * halves — finish writing before reading-side errors matter, or use a
	 * uni stream). Throws E_SINK_READ_ACTIVE once facade reading started.
	 *
	 * @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	openReadSink(opts?: StreamSinkOptions): StreamSinkHandle {
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) throw streamError("E_STREAM_RESET");
		if (
			this.readableDidRead ||
			this.readableFlowing !== null ||
			this.#directReadStarted
		) {
			throw streamError("E_SINK_READ_ACTIVE");
		}
		return openReadSinkOnNativeHandle(h, opts);
	}
}

// ---------------------------------------------------------------------------
// Outgoing uni stream (Writable)
// ---------------------------------------------------------------------------

export interface SendStreamOptions extends WritableOptions {
	handleId: StreamHandleId;
	nativeHandle?: any;
	strictStreamErrors?: boolean;
}

export class SendStream
	extends Writable
	implements Resettable, WriteErrorSource, SessionEndable
{
	private readonly _handleId: StreamHandleId;
	#nativeHandle: any;
	#destroyed = false;
	#sessionEnded = false;
	/** The failure whose peer code the destroy-time reset echoes. */
	#sendError: Error | null = null;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;

	constructor(opts: SendStreamOptions) {
		super({
			...opts,
			autoDestroy: true,
			highWaterMark: opts.highWaterMark ?? 256 * 1024,
		});
		this._handleId = opts.handleId;
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		this.on("error", (err) => {
			if (this.listenerCount("error") > 1) return;
			const e = normalizeError(err);
			if (!SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS) {
				console.warn(
					`[webtransport] unhandled unidirectional send stream error: ${e.message}`,
				);
			}
			if (this.#strictStreamErrors)
				queueMicrotask(() => {
					throw e;
				});
		});
	}

	override _write(
		chunk: Buffer,
		_encoding: BufferEncoding,
		callback: (error?: Error | null) => void,
	): void {
		if (this.#sessionEnded) {
			callback(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			callback(streamError("E_STREAM_RESET"));
			return;
		}
		const fail = (reason: unknown): void => {
			const err = streamError(reason);
			this.#sendError = err;
			callback(err);
		};
		h.write(chunk)
			.then((code: string | null | undefined) =>
				typeof code === "string" ? fail(code) : callback(),
			)
			.catch(fail);
	}

	override _final(callback: (error?: Error | null) => void): void {
		if (this.#sessionEnded) {
			callback(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			callback();
			return;
		}
		const fail = (reason: unknown): void => {
			const err = streamError(reason);
			this.#sendError = err;
			callback(err);
		};
		try {
			const finishFn = h.finishWait ?? h.finish;
			if (typeof finishFn !== "function") {
				callback();
				return;
			}
			const ret = finishFn.call(h);
			if (ret && typeof ret.then === "function") {
				ret.then(
					(code: string | null | undefined) =>
						typeof code === "string" ? fail(code) : callback(),
					fail,
				);
				return;
			}
			callback();
		} catch (err) {
			fail(err);
		}
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
			if (error) {
				try {
					nativeHandle?.reset?.(
						this.#sendError ? sendResetCode(this.#sendError) : 0,
					);
				} catch (err) {
					const msg = err instanceof Error ? err.message : String(err);
					console.warn(
						`[webtransport] unidirectional send stream reset on destroy failed: ${msg}`,
					);
				}
			}
			try {
				nativeHandle?.dispose?.();
			} catch {
				// Resource disposal is best-effort during stream teardown.
			}
			this.#nativeHandle = null;
		}
		callback(error);
	}

	[WT_WRITE_ERROR](): Error | null {
		return this.#sessionEnded ? sessionClosedError() : this.#sendError;
	}

	/** The session ended: release the native handle; the next write or end fails. */
	[WT_SESSION_END](): void {
		if (this.#sessionEnded || this.writableFinished) return;
		this.#sessionEnded = true;
		const handle = this.#nativeHandle;
		this.#nativeHandle = null;
		try {
			handle?.dispose?.();
		} catch {
			// Session teardown may already have closed the native stream.
		}
	}

	[WT_RESET](code?: number): void {
		const resetCode = checkStreamErrorCode(code);
		this.#nativeHandle?.reset(resetCode);
		this.destroy();
	}
}

// ---------------------------------------------------------------------------
// Incoming uni stream (Readable)
// ---------------------------------------------------------------------------

export interface RecvStreamOptions extends ReadableOptions {
	handleId: StreamHandleId;
	nativeHandle?: any;
	strictStreamErrors?: boolean;
}

export class RecvStream
	extends Readable
	implements StopSendable, SessionEndable
{
	private readonly _handleId: StreamHandleId;
	#nativeHandle: any;
	#destroyed = false;
	#sessionEnded = false;
	#directRead = false;
	/** A direct web readable began reading the handle (sink exclusivity). */
	#directReadStarted = false;
	#strictStreamErrors = DEFAULT_STRICT_STREAM_ERRORS;

	constructor(opts: RecvStreamOptions) {
		super({
			...opts,
			autoDestroy: true,
			highWaterMark: opts.highWaterMark ?? 256 * 1024,
		});
		this._handleId = opts.handleId;
		this.#nativeHandle = opts.nativeHandle;
		this.#strictStreamErrors =
			opts.strictStreamErrors ?? DEFAULT_STRICT_STREAM_ERRORS;
		this.on("error", (err) => {
			if (this.listenerCount("error") > 1) return;
			const e = normalizeError(err);
			if (!SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS) {
				console.warn(
					`[webtransport] unhandled unidirectional recv stream error: ${e.message}`,
				);
			}
			if (this.#strictStreamErrors)
				queueMicrotask(() => {
					throw e;
				});
		});
	}

	/**
	 * Hand the stream to a direct web readable. EOF destroys cleanly (what
	 * autoDestroy did after "end"); a failed read sends STOP_SENDING(0) and
	 * destroys (what `destroy(err)` did, without a Node "error" event the web
	 * stream already carries); a cancel stops sending with the reason's code
	 * and destroys.
	 */
	[WT_DIRECT_READ_OWNER](
		mapping: DirectReadMapping,
	): NativeReadableOwner | null {
		if (this.#directRead || !this.#nativeHandle || this.#destroyed) return null;
		this.#directRead = true;
		return {
			current: () => (this.#destroyed ? null : this.#nativeHandle),
			releasedError: () =>
				this.#sessionEnded ? sessionClosedError() : undefined,
			onRead: () => {
				this.#directReadStarted = true;
			},
			onEnd: () => {
				if (!this.destroyed) this.destroy();
			},
			onError: (err) => {
				const mapped = mapping.toError(err);
				try {
					this.#nativeHandle?.stopSending?.(0);
				} catch {
					// Session teardown may already have closed the native stream.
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
	}

	override _read(_size: number): void {
		// The web readable owns the stream; see BidiStream._read.
		if (this.#directRead) return;
		if (this.#sessionEnded) {
			this.destroy(sessionClosedError());
			return;
		}
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) {
			this.push(null);
			return;
		}
		// One crossing, one push: batching enlarges the chunk and never turns a
		// single push into a loop, so `push() === false` still stops the reader
		// exactly where it did before.
		readStreamChunk(h)
			.then((buf: Uint8Array | string | null) => {
				if (this.#sessionEnded) {
					this.destroy(sessionClosedError());
					return;
				}
				// Never-reject sentinel: a string result IS an error code
				// (see unwrapNativeValue) — never deliverable as payload.
				if (typeof buf === "string") {
					this.destroy(streamError(buf));
					return;
				}
				if (buf && !this.#destroyed) this.push(buf);
				else this.push(null);
			})
			.catch((err: unknown) =>
				this.destroy(
					this.#sessionEnded ? sessionClosedError() : streamError(err),
				),
			);
	}

	/** See BidiStream's WT_SESSION_END: same rule for the receive half alone. */
	[WT_SESSION_END](): void {
		if (this.#sessionEnded || this.#destroyed || this.readableEnded) return;
		this.#sessionEnded = true;
		if (this.#directRead || this.readableLength > 0) {
			this.destroy(this.#directRead ? undefined : sessionClosedError());
			return;
		}
		const handle = this.#nativeHandle;
		this.#nativeHandle = null;
		try {
			handle?.dispose?.();
		} catch {
			// Session teardown may already have closed the native stream.
		}
	}

	override _destroy(
		error: Error | null,
		callback: (error?: Error | null) => void,
	): void {
		if (!this.#destroyed) {
			this.#destroyed = true;
			const nativeHandle = this.#nativeHandle;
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
			this.#nativeHandle = null;
		}
		callback(error);
	}

	[WT_STOP_SENDING](code?: number): void {
		const stopCode = checkStreamErrorCode(code);
		this.#nativeHandle?.stopSending(stopCode);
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
		const h = this.#nativeHandle;
		if (!h || this.#destroyed) throw streamError("E_STREAM_RESET");
		if (
			this.readableDidRead ||
			this.readableFlowing !== null ||
			this.#directReadStarted
		) {
			throw streamError("E_SINK_READ_ACTIVE");
		}
		return openReadSinkOnNativeHandle(h, opts);
	}
}
