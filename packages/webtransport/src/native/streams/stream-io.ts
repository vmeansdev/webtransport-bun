import type { EventEmitter } from "node:events";
import type { Readable } from "node:stream";
import {
	openReadSinkOnNativeHandle,
	type StreamSinkHandle,
	type StreamSinkOptions,
} from "../../sink/sink.js";
import { readStreamChunk } from "../recv/stream-chunk-batch.js";
import { activityOf } from "../../shared/stream-idle.js";
import type { NativeSendStreamHandle } from "../addon-stream-types.js";
import {
	finishNativeSendHandle,
	endsWithSession,
	normalizeError,
	SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS,
	sessionClosedError,
	streamError,
} from "./stream-common.js";

type Callback = (error?: Error | null) => void;

/**
 * Warn about an "error" event nobody else listens for, and rethrow it under
 * strict stream errors. `kind` names the stream in the warning.
 */
export function reportUnhandledStreamErrors(
	stream: EventEmitter,
	kind: string,
	strict: boolean,
): void {
	stream.on("error", (err) => {
		if (stream.listenerCount("error") > 1) return;
		const e = normalizeError(err);
		if (!SUPPRESS_UNHANDLED_STREAM_ERROR_LOGS) {
			console.warn(`[webtransport] unhandled ${kind} error: ${e.message}`);
		}
		if (strict)
			queueMicrotask(() => {
				throw e;
			});
	});
}

/**
 * One Node `_read` from a native handle: E_SESSION_CLOSED once the session
 * ended, EOF once the handle is gone, else one native crossing and one push.
 * The stream counts as waited on (not idle) until the crossing is answered.
 * A read that fails with E_SESSION_CLOSED calls `endWithSession` before the
 * stream is destroyed, so the stream ends with its session.
 */
export function readNativeIntoNode(
	stream: Readable,
	h: unknown,
	state: {
		sessionEnded(): boolean;
		destroyed(): boolean;
		endWithSession(): void;
	},
): void {
	if (state.sessionEnded()) {
		stream.destroy(sessionClosedError());
		return;
	}
	if (!h || state.destroyed()) {
		stream.push(null);
		return;
	}
	const fail = (reason: unknown) => {
		const err = streamError(reason);
		if (endsWithSession(err)) state.endWithSession();
		stream.destroy(err);
	};
	let activity = activityOf(stream);
	activity?.engage();
	const answered = () => {
		activity?.disengage();
		activity = undefined;
	};
	// One crossing, one push: batching enlarges the chunk and never turns a
	// single push into a loop, so `push() === false` still stops the reader
	// exactly where it did before.
	readStreamChunk(h as Parameters<typeof readStreamChunk>[0])
		.then((buf: Uint8Array | string | null) => {
			answered();
			if (state.sessionEnded()) {
				stream.destroy(sessionClosedError());
				return;
			}
			// Never-reject sentinel: a string result IS an error code
			// (see unwrapNativeValue) — never deliverable as payload.
			if (typeof buf === "string") {
				fail(buf);
				return;
			}
			if (buf && !state.destroyed()) stream.push(buf);
			else stream.push(null);
		})
		.catch((err: unknown) => {
			answered();
			if (state.sessionEnded()) stream.destroy(sessionClosedError());
			else fail(err);
		});
}

/** @internal What a native Node stream's `_write` and `_final` check first. */
export type NodeSendState = {
	sessionEnded: boolean;
	/** The failure that already ended the send half, if the stream keeps one. */
	sendError: Error | null;
	/** The live handle, or null once the stream released it. */
	handle: NativeSendStreamHandle | null;
};

/**
 * @internal
 * A Node `_write` on a native handle: E_SESSION_CLOSED once the session
 * ended, the earlier send failure, E_STREAM_RESET once the handle is gone,
 * else the native write.
 */
export function writeNodeChunk(
	state: NodeSendState,
	chunk: Buffer,
	callback: Callback,
	onFail: (err: Error) => void,
): void {
	if (state.sessionEnded) callback(sessionClosedError());
	else if (state.sendError) callback(state.sendError);
	else if (!state.handle) callback(streamError("E_STREAM_RESET"));
	else writeNativeChunk(state.handle, chunk, callback, onFail);
}

/**
 * @internal
 * A Node `_final` on a native handle: E_SESSION_CLOSED once the session
 * ended, nothing once the handle is gone, else the native finish.
 */
export function finishNodeWriter(
	state: NodeSendState,
	callback: Callback,
	onFail: (err: Error) => void,
): void {
	if (state.sessionEnded) callback(sessionClosedError());
	else if (!state.handle) callback();
	else finishNativeWriter(state.handle, callback, onFail);
}

/** @internal Write `chunk` to a native send handle; a failure goes to `onFail` first. */
export function writeNativeChunk(
	h: NativeSendStreamHandle,
	chunk: Buffer,
	callback: Callback,
	onFail: (err: Error) => void,
): void {
	const fail = (reason: unknown): void => {
		const err = streamError(reason);
		onFail(err);
		callback(err);
	};
	h.write(chunk)
		.then((code) => (typeof code === "string" ? fail(code) : callback()))
		.catch(fail);
}

/** @internal Finish a native send handle; a failure goes to `onFail` first. */
export function finishNativeWriter(
	h: NativeSendStreamHandle,
	callback: Callback,
	onFail: (err: Error) => void,
): void {
	finishNativeSendHandle(h, callback, (reason: unknown): void => {
		const err = streamError(reason);
		onFail(err);
		callback(err);
	});
}

/**
 * Hand a Node stream's receive half to a native sink: refused once the
 * handle is gone or facade reading started (Node or direct web reads).
 */
export function openNodeReadSink(
	stream: Readable,
	h: unknown,
	unavailable: boolean,
	directReadStarted: boolean,
	opts?: StreamSinkOptions,
): StreamSinkHandle {
	if (!h || unavailable) throw streamError("E_STREAM_RESET");
	if (
		stream.readableDidRead ||
		stream.readableFlowing !== null ||
		directReadStarted
	) {
		throw streamError("E_SINK_READ_ACTIVE");
	}
	const sink = openReadSinkOnNativeHandle(
		h as Parameters<typeof openReadSinkOnNativeHandle>[0],
		opts,
	);
	return activityOf(stream)?.attachSink(sink) ?? sink;
}
