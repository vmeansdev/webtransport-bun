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
import { peerStreamErrorCode, WebTransportError } from "../errors.js";
import type { NativeReadableOwner } from "../native-readable.js";
import {
	openReadSinkOnNativeHandle,
	type StreamSinkHandle,
	type StreamSinkOptions,
} from "../sink.js";
import { readStreamChunk } from "../stream-chunk-batch.js";
import type { ErrorCode } from "../types.js";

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

/** What the web layer supplies so this module needs no error mapping. */
export type DirectReadMapping = {
	/** The error a failed read puts on the web stream. */
	toError(err: unknown): unknown;
	/** The STOP_SENDING code a cancel reason carries. */
	cancelCode(reason: unknown): number;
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
 * The code a failed write resets the send half with: the peer's own code when
 * it stopped us (STOP_SENDING echoes back as RESET_STREAM), else 0.
 */
export function sendResetCode(err: Error): number {
	return err instanceof WebTransportError ? (err.streamErrorCode ?? 0) : 0;
}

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
			nativeHandle?.reset?.(sendError ? sendResetCode(sendError) : 0);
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
