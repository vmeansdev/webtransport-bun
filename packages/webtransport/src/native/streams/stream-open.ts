import {
	createMonotonicDeadline,
	sleep,
	withDeadline,
} from "../../shared/deadline.js";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_INVALID_ARGUMENT,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../../shared/errors.js";
import { assertKnownKeys, optionKeys } from "../../shared/options/options.js";
import type { ErrorCode } from "../../shared/types.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import {
	shouldRetryStreamOpen,
	toWebTransportError,
} from "../error-helpers.js";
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

/** @internal */
export function boundNativeCapacityWait(
	handle: {
		waitBidiCapacity?: (remainingMs: number) => Promise<void>;
		waitUniCapacity?: (remainingMs: number) => Promise<void>;
	},
	kind: "bidi" | "uni",
): ((remainingMs: number) => Promise<void>) | undefined {
	let fn: ((remainingMs: number) => Promise<void>) | undefined;
	switch (kind) {
		case "bidi":
			fn = handle.waitBidiCapacity;
			break;
		case "uni":
			fn = handle.waitUniCapacity;
			break;
		default: {
			const _exhaustive: never = kind;
			return _exhaustive;
		}
	}
	if (typeof fn !== "function") return undefined;
	return (remainingMs) => fn.call(handle, remainingMs);
}

/** @internal */
export async function openStreamWithWait<T>(
	openFn: () => Promise<T>,
	options: StreamOpenOptions | undefined,
	backpressureTimeoutMs: number,
	isClosed: () => boolean,
	waitForCapacity?: (remainingMs: number) => Promise<void>,
	strictW3CErrors?: boolean,
): Promise<T> {
	const waitUntilAvailable = parseWaitUntilAvailable(options, strictW3CErrors);
	if (!waitUntilAvailable) {
		return openFn();
	}
	const waitForSlot = waitForCapacity ?? createPollingCapacityWaiter(isClosed);
	// A local slot has a wakeup; the peer's stream credit has none, so a
	// refusal for lack of it is retried with backoff.
	const waitForPeerCredit = createPollingCapacityWaiter(isClosed);
	const deadline = createMonotonicDeadline(backpressureTimeoutMs);
	const timeoutMs = deadline.timeoutMs;
	while (true) {
		if (isClosed()) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		try {
			return await openFn();
		} catch (err) {
			if (!shouldRetryStreamOpen(err)) {
				throw toWebTransportError(err, strictW3CErrors);
			}
			if (deadline.expired()) {
				throw new WebTransportError(
					E_BACKPRESSURE_TIMEOUT as ErrorCode,
					`E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after ${timeoutMs}ms`,
				);
			}
			const remaining = deadline.remainingMs();
			const wait = isPeerStreamCreditRefusal(err)
				? waitForPeerCredit
				: waitForSlot;
			await withDeadline(wait(Math.max(1, remaining)), Math.max(1, remaining), {
				timeoutMessage: `E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after ${timeoutMs}ms`,
			});
		}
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

/** Detail of the addon's refusal of an open the peer gave no stream credit for. */
const PEER_STREAM_CREDIT_DETAIL = "no stream credit from the peer";

function isPeerStreamCreditRefusal(err: unknown): boolean {
	const message = err instanceof Error ? err.message : String(err);
	return message.includes(PEER_STREAM_CREDIT_DETAIL);
}

/** @internal */
export function createPollingCapacityWaiter(
	isClosed: () => boolean,
): (remainingMs: number) => Promise<void> {
	let backoffMs = 2;
	return async (remainingMs: number): Promise<void> => {
		if (isClosed()) {
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		}
		const sleepMs = Math.max(1, Math.min(backoffMs, remainingMs));
		backoffMs = Math.min(backoffMs * 2, 64);
		await sleep(sleepMs);
	};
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
