/**
 * Node stream wrappers for WebTransport QUIC streams.
 *
 * All bidi streams are exposed as Duplex.
 * Outgoing uni streams are Writable, incoming uni streams are Readable.
 *
 * Stream control extensions (reset / stopSending) are attached via symbols
 * to avoid name collisions with Node stream methods.
 */

import type { Duplex, Readable, Writable } from "node:stream";
import {
	E_SESSION_CLOSED,
	peerStreamErrorCode,
	sendResetCode,
	WebTransportError,
} from "../../shared/errors.js";
import type { NativeReadableOwner } from "../recv/native-readable.js";
import { activityOf, type StreamActivity } from "../../shared/stream-idle.js";
import type { ErrorCode } from "../../shared/types.js";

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

export function sessionClosedError(): WebTransportError {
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
	#handles = new Set<WeakRef<NativeDisposable>>();
	#ended = false;
	#released: Promise<unknown> | undefined;

	/** @internal `idle` learns of every stream handed out, and of its end. */
	constructor(private readonly idle?: StreamRegistry) {}

	/**
	 * `nativeHandle` is the stream's native handle, disposed once the
	 * session's connection has closed (see {@link end}); held weakly too.
	 */
	track<T extends SessionEndable & (Duplex | Writable | Readable)>(
		stream: T,
		nativeHandle?: NativeDisposable,
	): T {
		if (this.#ended) {
			stream[WT_SESSION_END]();
			if (nativeHandle) disposeAfter(this.#released, [nativeHandle]);
			return stream;
		}
		const ref = new WeakRef<SessionEndable>(stream);
		this.#live.add(ref);
		if (nativeHandle) this.#handles.add(new WeakRef(nativeHandle));
		const activity = activityOf(stream);
		stream.once("close", () => {
			this.#live.delete(ref);
			if (activity) this.idle?.delete(activity);
		});
		if (activity) this.idle?.add(activity, stream);
		return stream;
	}

	/**
	 * End every live stream. Once `released` settles (the session's
	 * connection has closed, so nothing a disposed handle drops can reach the
	 * wire) dispose every tracked native handle still alive: each one owns
	 * the connection, so a stream the application keeps would otherwise keep
	 * the connection and its UDP socket until garbage collection.
	 */
	end(released?: Promise<unknown>): void {
		if (this.#ended) return;
		this.#ended = true;
		this.#released = released;
		const live = [...this.#live];
		this.#live.clear();
		for (const ref of live) ref.deref()?.[WT_SESSION_END]();
		const handles = [...this.#handles];
		this.#handles.clear();
		disposeAfter(released, handles);
	}
}

/** @internal Where a session records the streams it hands out (`streamsIdle`). */
export type StreamRegistry = {
	add(activity: StreamActivity, owner?: object): void;
	delete(activity: StreamActivity): void;
};

/** A native stream handle as {@link SessionStreams} disposes it. */
export type NativeDisposable = { dispose?(): unknown };

function disposeAfter(
	released: Promise<unknown> | undefined,
	handles: (NativeDisposable | WeakRef<NativeDisposable>)[],
): void {
	if (!released || handles.length === 0) return;
	// Held from now until the connection has closed: a handle collected
	// sooner would be finalised, and an unfinished send half it let go of
	// would be finished on the still-open connection.
	const held = handles.map((entry) =>
		entry instanceof WeakRef ? entry.deref() : entry,
	);
	const dispose = () => {
		for (const handle of held) {
			try {
				handle?.dispose?.();
			} catch {
				// Disposal is best-effort once the connection is gone.
			}
		}
	};
	released.then(dispose, dispose);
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

/**
 * @internal Whether a stream failed because its session is ending: a read or write
 * failing with E_SESSION_CLOSED, which the peer's WT_SESSION_GONE also reads
 * as. Such a stream ends with its session (see {@link WT_SESSION_END}):
 * nothing of its own goes on the wire, where a STOP_SENDING or RESET_STREAM
 * with code 0 could reach the peer ahead of the close.
 */
export function endsWithSession(err: unknown): boolean {
	if (err == null) return false;
	const error = streamError(err);
	return error instanceof WebTransportError && error.code === E_SESSION_CLOSED;
}

/** Stream that supports reset via WT_RESET. */
export type Resettable = { [WT_RESET](code?: number): void };
/** Stream that supports stopSending via WT_STOP_SENDING. */
export type StopSendable = { [WT_STOP_SENDING](code?: number): void };

// ---------------------------------------------------------------------------
// Internal handle type (opaque id referencing native StreamHandle)
// ---------------------------------------------------------------------------
export type StreamHandleId = number;
export const DEFAULT_STRICT_STREAM_ERRORS =
	process.env.WEBTRANSPORT_STRICT_STREAM_ERRORS === "1";
export const SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS =
	process.env.WEBTRANSPORT_SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS === "1";

export function normalizeError(err: unknown): Error {
	return err instanceof Error ? err : new Error(String(err));
}

const STREAM_ERROR_CODE_RE = /\bE_[A-Z0-9_]+/;

/**
 * A stream failure that carries its stable E_* code on `.code`, as the
 * server's web streams and the open/connect paths already do. Native
 * stream calls report failures as `E_CODE[: detail]` strings.
 */
export function streamError(reason: unknown): Error {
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

export function finishNativeSendHandle(
	h: any,
	callback: (error?: Error | null) => void,
	fail: (reason: unknown) => void,
): void {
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

export function teardownNativeBidiHandle(
	nativeHandle: any,
	shouldAbort: boolean,
	sendError: Error | null,
): void {
	if (shouldAbort) {
		try {
			nativeHandle?.stopSending?.(0);
		} catch {
			// Session teardown may already have closed the native stream.
		}
		try {
			nativeHandle?.reset?.(sendResetCode(sendError));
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
}
