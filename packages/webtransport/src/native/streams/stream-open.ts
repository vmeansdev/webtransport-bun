import {
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../../shared/errors.js";
import { assertKnownKeys, optionKeys } from "../../shared/options/options.js";
import type { ErrorCode } from "../../shared/types.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import type {
	NativeBidiStreamHandle,
	NativeSendStreamHandle,
	NativeStreamOpener,
} from "../addon-types.js";
import { type NativeFailure, unwrapNative } from "../native-failure.js";
import type { SessionIdleStreams } from "../session/session-idle.js";
import type { StreamOpenOptions } from "../types/types-session.js";

const STREAM_OPEN_OPTION_KEYS = optionKeys<StreamOpenOptions>()([
	"waitUntilAvailable",
]);

/** @internal */
export function parseWaitUntilAvailable(
	options?: StreamOpenOptions,
	strictW3CErrors?: boolean,
): boolean {
	assertKnownKeys(options, STREAM_OPEN_OPTION_KEYS, undefined, strictW3CErrors);
	const value = options?.waitUntilAvailable;
	if (value === undefined) return false;
	if (typeof value !== "boolean") {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: waitUntilAvailable must be a boolean",
			strictW3CErrors,
		);
	}
	return value;
}

/**
 * What a W3C facade passes on to the session's stream open: its one session
 * option. `sendOrder` and `sendGroup` are the facade's own scheduling, and the
 * session refuses keys it does not take.
 *
 * @internal
 */
export function sessionStreamOpenOptions(options?: {
	waitUntilAvailable?: boolean;
}): StreamOpenOptions | undefined {
	return options?.waitUntilAvailable === undefined
		? undefined
		: { waitUntilAvailable: options.waitUntilAvailable };
}

/**
 * Opens a stream, and under `waitUntilAvailable` waits up to `timeoutMs` for
 * one. The first try never waits, so that a refusal reaches the idle-stream
 * warning at once.
 *
 * @internal
 */
export async function openNativeStream(
	handle: NativeStreamOpener,
	kind: "bidi" | "uni",
	options: StreamOpenOptions | undefined,
	timeoutMs: number,
	idle: Pick<SessionIdleStreams, "reportRefusals">,
	strictW3CErrors?: boolean,
): Promise<NativeBidiStreamHandle | NativeSendStreamHandle> {
	const waitUntilAvailable = parseWaitUntilAvailable(options, strictW3CErrors);
	const settle = (
		opening: Promise<
			NativeBidiStreamHandle | NativeSendStreamHandle | NativeFailure
		>,
	) => idle.reportRefusals(opening.then(unwrapNative));
	try {
		return await settle(
			kind === "bidi" ? handle.createBidiStream() : handle.createUniStream(),
		);
	} catch (err) {
		const { code, noPeerCredit } = err as Partial<NativeFailure>;
		if (!waitUntilAvailable || code !== E_LIMIT_EXCEEDED) throw err;
		const ms = Math.max(1, Math.floor(timeoutMs));
		return settle(
			kind === "bidi"
				? handle.openBidiStreamWithin(ms, !noPeerCredit)
				: handle.openUniStreamWithin(ms, !noPeerCredit),
		);
	}
}

/**
 * The last step of every stream open: `adopt` hands the opened stream to its
 * session, so the session's end ends it and releases its native handle, and
 * the open then rejects with E_SESSION_CLOSED if the session ended while the
 * open was in flight. A waiting open woken by the slots a closing session
 * gives back, or any open the addon completed just as `close()` ran, never
 * hands the caller a stream that is already dead.
 *
 * @internal
 */
export function adoptOpenedStream<T>(
	adopt: () => T,
	isClosed: () => boolean,
): T {
	const stream = adopt();
	if (isClosed()) throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
	return stream;
}

/** @internal */
export type NodeStreamClass<T> = new (opts: {
	handleId: number;
	nativeHandle: unknown;
}) => T;

/** @internal The Node stream `Stream` for an addon stream handle. */
export function wrapNative<T>(
	Stream: NodeStreamClass<T>,
	nativeStream: { readonly id: number },
): T {
	return new Stream({
		handleId: nativeStream.id ?? 0,
		nativeHandle: nativeStream,
	});
}
