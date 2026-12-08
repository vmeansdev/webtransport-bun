import {
	E_BACKPRESSURE_TIMEOUT,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../errors.js";
import type { W3CClientOptionSurface } from "../w3c-client-options.js";
import { createW3CMappedError } from "../w3c-client-options.js";
import type { WasmWebTransport } from "../wasm-webtransport.js";

export interface WebTransportBidirectionalStream {
	readonly readable: ReadableStream<Uint8Array>;
	readonly writable: WritableStream<Uint8Array>;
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

/** Options for {@link WasmWebTransport} — W3C-shaped, validated loudly. */
export type WasmWebTransportOptions = W3CClientOptionSurface;

export type StreamOpenOptions = {
	waitUntilAvailable?: boolean;
	sendOrder?: number;
	sendGroup?: WasmWebTransportSendGroup | null;
};

/** Minimal send-group handle for API parity with the native facade. */
export class WasmWebTransportSendGroup {
	private constructor(
		private readonly transport: WasmWebTransport,
		private readonly id: number,
	) {}

	/** @internal */
	static _create(
		transport: WasmWebTransport,
		id: number,
	): WasmWebTransportSendGroup {
		return new WasmWebTransportSendGroup(transport, id);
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
	while (true) {
		if (isClosed()) {
			throw new WebTransportError(E_SESSION_CLOSED);
		}
		try {
			return openFn();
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
		}
	}
}
