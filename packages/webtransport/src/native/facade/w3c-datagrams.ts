import { toUint8Array } from "../../shared/buffer-source.js";
import {
	type ByteController,
	closeByteStream,
	readMayBeWaiting,
} from "../../shared/byte-stream.js";
import { E_SESSION_CLOSED } from "../../shared/errors.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import type { SendPolicy } from "../../shared/send-scheduler.js";
import type { ErrorCode } from "../../shared/types.js";
import type { ClientSession } from "../types/types-session.js";

/** Internal transport state for facade method guards */
/** @internal */
export type WebTransportState =
	| "connecting"
	| "connected"
	| "draining"
	| "closed"
	| "failed";

/** @internal */
export interface WebTransportDatagramHost {
	_getSession(): Promise<ClientSession>;
	_getMaxDatagramSize(): number;
	_getState(): WebTransportState;
	_isStrictW3CErrors(): boolean;
	_resolveSendPolicy(options?: {
		sendOrder?: number;
		sendGroup?: WebTransportSendGroup | null;
		waitUntilAvailable?: boolean;
	}): SendPolicy;
	_getSendGroupStats(groupId: number): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}>;
	_sendDatagramWithPolicy(chunk: Uint8Array, policy: SendPolicy): Promise<void>;
	_recordIncomingDatagram(chunk: Uint8Array): void;
}

/** W3C WebTransportDatagramDuplexStream: readable, writable (compat), createWritable(), maxDatagramSize. */
export type WebTransportDatagramDuplexStream = {
	readonly readable: ReadableStream<Uint8Array>;
	/** Backward compat: default writable. Prefer createWritable() for multiple writers. */
	readonly writable: WritableStream<Uint8Array>;
	createWritable(options?: {
		sendGroup?: WebTransportSendGroup | null;
		sendOrder?: number;
	}): WritableStream<Uint8Array>;
	readonly maxDatagramSize: number;
};

const sendGroupKey = Symbol("WebTransportSendGroup");

/**
 * W3C-style send group object used by sendOrder/sendGroup options. As in W3C
 * it has no constructor: get one from {@link WebTransport.createSendGroup};
 * `new WebTransportSendGroup()` throws `TypeError`.
 */
export class WebTransportSendGroup {
	readonly #transport: WebTransportDatagramHost;
	readonly #id: number;
	private constructor(
		key: unknown,
		transport: WebTransportDatagramHost,
		id: number,
	) {
		if (key !== sendGroupKey) throw new TypeError("Illegal constructor");
		this.#transport = transport;
		this.#id = id;
	}
	/** @internal */
	static _create(
		transport: WebTransportDatagramHost,
		id: number,
	): WebTransportSendGroup {
		return new WebTransportSendGroup(sendGroupKey, transport, id);
	}
	/** @internal */
	_getTransport(): WebTransportDatagramHost {
		return this.#transport;
	}
	/** @internal */
	_getId(): number {
		return this.#id;
	}
	async getStats(): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}> {
		return this.#transport._getSendGroupStats(this.#id);
	}
}

/** @internal */
export function createDatagramWritable(
	wt: WebTransportDatagramHost,
	policy: SendPolicy,
): WritableStream<Uint8Array> {
	return new WritableStream<Uint8Array>({
		async write(chunk) {
			await wt._sendDatagramWithPolicy(toUint8Array(chunk), policy);
		},
	});
}

/** @internal */
export function createDatagramStreams(
	wt: WebTransportDatagramHost,
	readableType: "bytes" | "default",
): WebTransportDatagramDuplexStream {
	let iter: AsyncIterator<Uint8Array> | null = null;
	let cancelled = false;
	const getNext = async (): Promise<IteratorResult<Uint8Array>> => {
		if (!iter) {
			const s = await wt._getSession();
			iter = s.incomingDatagrams()[Symbol.asyncIterator]();
		}
		return iter.next();
	};

	const serve = (
		controller:
			| ReadableStreamDefaultController<Uint8Array>
			| ReadableByteStreamController,
		value: Uint8Array,
	) => {
		wt._recordIncomingDatagram(value);
		// An empty message contributes no bytes to an open byte stream.
		// Leave the read outstanding for the next datagram or session close.
		if (readableType === "bytes" && value.byteLength === 0) return;
		const chunk = new Uint8Array(value);
		const byteController = controller as ReadableByteStreamController;
		if (
			readableType === "bytes" &&
			byteController.byobRequest &&
			byteController.byobRequest.view
		) {
			const view = byteController.byobRequest.view as Uint8Array;
			if (view.byteLength < chunk.length) {
				throw new RangeError("BYOB buffer smaller than datagram size");
			}
			view.set(chunk.subarray(0, chunk.length));
			byteController.byobRequest.respond(chunk.length);
			return;
		}
		controller.enqueue(chunk);
	};

	const pull = async (
		controller:
			| ReadableStreamDefaultController<Uint8Array>
			| ReadableByteStreamController,
	) => {
		// Bun pulls a byte stream once for several waiting reads and not again
		// after serving one: keep serving while one may still wait, so at most
		// one datagram waits in the readable's queue. A default stream is
		// pulled per read.
		do {
			const { done, value } = await getNext();
			if (cancelled) return;
			if (done) {
				// A BYOB read waiting here settles only with respond(0).
				if (readableType === "bytes") {
					closeByteStream(controller as unknown as ByteController);
				} else controller.close();
				return;
			}
			serve(controller, value);
		} while (
			readableType === "bytes" &&
			readMayBeWaiting(controller as unknown as ByteController)
		);
	};

	const readable =
		readableType === "bytes"
			? new ReadableStream<Uint8Array>(
					{
						type: "bytes",
						pull,
						cancel() {
							cancelled = true;
						},
					} as unknown as object,
					{ highWaterMark: 0 },
				)
			: new ReadableStream<Uint8Array>({ pull }, { highWaterMark: 0 });
	const writable = createDatagramWritable(wt, { groupId: 0, sendOrder: 0 });
	return {
		readable,
		writable,
		createWritable(options?: {
			sendGroup?: WebTransportSendGroup | null;
			sendOrder?: number;
		}): WritableStream<Uint8Array> {
			const state = wt._getState();
			if (state === "closed" || state === "failed") {
				throw createMappedError(
					E_SESSION_CLOSED as ErrorCode,
					`${E_SESSION_CLOSED}: transport is closed or failed`,
					wt._isStrictW3CErrors(),
				);
			}
			return createDatagramWritable(wt, wt._resolveSendPolicy(options));
		},
		get maxDatagramSize(): number {
			return wt._getMaxDatagramSize();
		},
	};
}
