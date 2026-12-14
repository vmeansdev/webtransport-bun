import {
	E_BACKPRESSURE_TIMEOUT,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../../shared/errors.js";
import type {
	FacadeReceiveStream,
	WebTransportSendStream,
} from "../../shared/facade-streams.js";
import {
	createW3CMappedError,
	validateW3CWrapOptions,
	type W3CWrapOptions,
} from "../../shared/options/w3c-client-options.js";
import type { WasmWebTransport } from "./wasm-webtransport.js";

export interface WebTransportBidirectionalStream {
	readonly readable: FacadeReceiveStream;
	readonly writable: WebTransportSendStream;
}

export type WebTransportDatagramDuplexStream = {
	readonly readable: ReadableStream<Uint8Array>;
	readonly writable: WritableStream<Uint8Array>;
	createWritable(options?: {
		sendGroup?: unknown | null;
		sendOrder?: number;
	}): WritableStream<Uint8Array>;
	readonly maxDatagramSize: number;
};

/**
 * Options for {@link WasmWebTransport}, which wraps a session that is already
 * connected: only what applies to the facade. Connect-time options
 * (`congestionControl`, `allowPooling`, `requireUnreliable`,
 * `serverCertificateHashes`, `tls`, `limits`) are refused with
 * `E_INVALID_ARGUMENT`; pass them to `connectWasm`.
 */
export type WasmWebTransportOptions = W3CWrapOptions;

export type StreamOpenOptions = {
	waitUntilAvailable?: boolean;
	sendOrder?: number;
	sendGroup?: WasmWebTransportSendGroup | null;
};

const sendGroupKey = Symbol("WasmWebTransportSendGroup");

/**
 * Send-group handle, as the native `WebTransportSendGroup`. It has no
 * constructor: get one from {@link WasmWebTransport.createSendGroup};
 * `new WasmWebTransportSendGroup()` throws `TypeError`.
 */
export class WasmWebTransportSendGroup {
	private readonly transport: WasmWebTransport;
	private readonly id: number;

	private constructor(key: unknown, transport: WasmWebTransport, id: number) {
		if (key !== sendGroupKey) throw new TypeError("Illegal constructor");
		this.transport = transport;
		this.id = id;
	}

	/** @internal */
	static _create(
		transport: WasmWebTransport,
		id: number,
	): WasmWebTransportSendGroup {
		return new WasmWebTransportSendGroup(sendGroupKey, transport, id);
	}

	/** @internal */
	_getId(): number {
		return this.id;
	}

	/** @internal */
	_getTransport(): WasmWebTransport {
		return this.transport;
	}

	async getStats(): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}> {
		return this.transport._getSendGroupStats(this.id);
	}
}

function shouldRetryStreamOpen(err: unknown): boolean {
	if (!(err instanceof WebTransportError)) {
		const msg = err instanceof Error ? err.message : String(err);
		return (
			msg.includes(E_LIMIT_EXCEEDED) ||
			msg.includes(E_QUEUE_FULL) ||
			msg.includes(E_BACKPRESSURE_TIMEOUT)
		);
	}
	return (
		err.code === E_LIMIT_EXCEEDED ||
		err.code === E_QUEUE_FULL ||
		err.code === E_BACKPRESSURE_TIMEOUT
	);
}

function sleep(ms: number): Promise<void> {
	return new Promise((resolve) => setTimeout(resolve, ms));
}

export async function openStreamWithWait<T>(
	openFn: () => T,
	retryFn: () => T,
	options: StreamOpenOptions | undefined,
	backpressureTimeoutMs: number,
	isClosed: () => boolean,
	strictW3CErrors: boolean,
): Promise<T> {
	const wait = options?.waitUntilAvailable;
	if (wait !== undefined && typeof wait !== "boolean") {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			"waitUntilAvailable must be a boolean",
			strictW3CErrors,
		);
	}
	if (!wait) return openFn();

	const started = Date.now();
	let backoffMs = 2;
	// Only the first refusal counts in limitExceededCount, as on native.
	let open = openFn;
	while (true) {
		if (isClosed()) {
			throw new WebTransportError(E_SESSION_CLOSED);
		}
		try {
			return open();
		} catch (err) {
			if (!shouldRetryStreamOpen(err)) throw err;
			const elapsed = Date.now() - started;
			if (elapsed >= backpressureTimeoutMs) {
				throw new WebTransportError(
					E_BACKPRESSURE_TIMEOUT,
					`E_BACKPRESSURE_TIMEOUT: waitUntilAvailable timed out after ${backpressureTimeoutMs}ms`,
				);
			}
			const remaining = Math.max(1, backpressureTimeoutMs - elapsed);
			await sleep(Math.min(backoffMs, remaining));
			backoffMs = Math.min(backoffMs * 2, 50);
			open = retryFn;
		}
	}
}

/**
 * Validate the options of `new WasmWebTransport(session, options)` without
 * building a facade: the same rule the constructor applies, so a connect-time
 * option (`congestionControl`, `allowPooling`, `requireUnreliable`,
 * `serverCertificateHashes`) is refused here as it is there. Pass those to
 * `connectWasm`, which validates them.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function validateWasmWebTransportOptions(
	options?: WasmWebTransportOptions,
): void {
	validateW3CWrapOptions(options);
}
