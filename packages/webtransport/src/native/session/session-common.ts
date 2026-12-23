import { toUint8Array } from "../../shared/buffer-source.js";
import { sendDatagramBatchChunked } from "../datagrams/datagram-batch.js";
import { E_SESSION_CLOSED, WebTransportError } from "../../shared/errors.js";
import type { CloseInfo, ErrorCode } from "../../shared/types.js";
import { native } from "../addon.js";
import type { NativeSessionHandle } from "../addon-types.js";
import { sendDatagramWithoutPromise } from "../datagrams/datagrams.js";
import { isSessionCloseError, toWebTransportError } from "../error-helpers.js";
import type { BufferSource } from "../types/types-session.js";
import { throwNativeCode } from "../native-failure.js";

const CLIENT_CLOSE_FLUSH_ON_EXIT_MS = 250;
let clientCloseFlushOnExitInstalled = false;

/** @internal */
export function flushClientClosesOnExit(): void {
	if (clientCloseFlushOnExitInstalled) return;
	clientCloseFlushOnExitInstalled = true;
	process.on("exit", () => {
		native?.flushClientCloses?.(CLIENT_CLOSE_FLUSH_ON_EXIT_MS);
	});
}

/** @internal */
export function raceDrainingWithClosed(
	handle: NativeSessionHandle,
	closedPromise: Promise<CloseInfo>,
): Promise<void> {
	return Promise.race(
		[
			handle.waitDraining?.(),
			closedPromise.then(
				() => undefined,
				() => undefined,
			),
		].filter((p): p is Promise<void> => p !== undefined),
	);
}

/** @internal */
export async function sendNativeDatagram(
	handle: NativeSessionHandle,
	closed: boolean,
	data: BufferSource,
	strictW3CErrors = false,
): Promise<void> {
	if (closed) throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
	const bytes = toUint8Array(data);
	try {
		const buf = Buffer.isBuffer(data) ? data : Buffer.from(bytes);
		if (sendDatagramWithoutPromise(handle, buf)) return;
		throwNativeCode(await handle.sendDatagram(buf));
	} catch (err) {
		throw toWebTransportError(err, strictW3CErrors);
	}
}

/** @internal */
export function sendNativeDatagramBatch(
	handle: NativeSessionHandle,
	closed: boolean,
	datagrams: readonly Uint8Array[],
	strictW3CErrors = false,
): Promise<{ sent: number; error?: WebTransportError }> {
	if (closed) throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
	return sendDatagramBatchChunked(
		(chunk, elapsedMs) => handle.sendDatagramBatch(chunk, elapsedMs),
		datagrams,
	).then(({ sent, code }) =>
		code === undefined
			? { sent }
			: {
					sent,
					error: toWebTransportError(
						new WebTransportError(code as ErrorCode),
						strictW3CErrors,
					),
				},
	);
}

/** @internal */
export async function runDiscardOp<T>(
	closed: boolean,
	fn: ((timeoutMs?: number) => Promise<T>) | undefined,
	timeoutMs?: number,
): Promise<T | null | undefined> {
	if (!fn) return undefined;
	if (closed) return null;
	try {
		return await fn(timeoutMs);
	} catch (err) {
		if (isSessionCloseError(err)) return null;
		throw toWebTransportError(err);
	}
}

/** @internal */
export async function runProbeOp<T>(
	closed: boolean,
	fn: (() => Promise<T>) | undefined,
	fallback: T,
): Promise<T> {
	if (closed) return fallback;
	try {
		return (await fn?.()) ?? fallback;
	} catch (err) {
		if (isSessionCloseError(err)) return fallback;
		throw toWebTransportError(err);
	}
}
