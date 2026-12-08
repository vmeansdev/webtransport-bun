import type { WasmPayloadReservation, WasmSession } from "../backend.js";
import type { SendPolicy } from "../send-scheduler.js";
import type { W3CDatagramsReadableType } from "../w3c-client-options.js";
import type { WasmWebTransport } from "../wasm-webtransport.js";

/**
 * Fixed internal bounds of the incoming datagram queue: the fixed equivalent of
 * W3C `incomingHighWaterMark`, which is not exposed. Both are small next to the
 * per-session byte budget (2 MiB by default) the queue draws from, so a slow
 * reader can never pin the whole budget. When either is exceeded the OLDEST
 * entry is dropped and its reservation released at once.
 */
export const DATAGRAM_QUEUE_MAX_ITEMS = 256;
export const DATAGRAM_QUEUE_MAX_BYTES = 256 * 1024;

/**
 * Count a datagram dropped at the facade in the manager's `datagramsDropped`.
 * A scripted session double may omit the hook; its drops go uncounted.
 */
function recordFacadeDatagramDrop(session: WasmSession): void {
	session.recordDatagramDropped?.();
}

export function createDatagramReadable(
	session: WasmSession,
	readableType: W3CDatagramsReadableType,
): {
	readable: ReadableStream<Uint8Array>;
	close: () => void;
	fail: (error: unknown) => void;
} {
	// Within the session's own byte budget: half of it at most, so a small
	// configured budget is never exceeded by the facade queue. Never below one
	// datagram (or the whole budget if that is smaller), or nothing could queue.
	const sessionBudget = session.maxQueuedBytesPerSession ?? Infinity;
	let oneDatagram = 0;
	try {
		oneDatagram = session.maxDatagramSize ?? 0;
	} catch {
		// A scripted session double without a manager has no live path size.
	}
	const maxQueuedBytes = Math.max(
		Math.min(DATAGRAM_QUEUE_MAX_BYTES, Math.floor(sessionBudget / 2)),
		Math.min(sessionBudget, oneDatagram),
	);
	let datagramPullPending = false;
	let queuedBytes = 0;
	const pendingDatagrams: Array<{
		data: Uint8Array;
		reservation?: WasmPayloadReservation;
	}> = [];
	let datagramsController:
		| ReadableStreamDefaultController<Uint8Array>
		| ReadableByteStreamController
		| null = null;
	let terminated = false;

	const releasePending = () => {
		for (const item of pendingDatagrams) item.reservation?.release();
		pendingDatagrams.length = 0;
		queuedBytes = 0;
	};

	const dropOldest = () => {
		const oldest = pendingDatagrams.shift();
		if (!oldest) return;
		queuedBytes -= oldest.data.byteLength;
		oldest.reservation?.release();
		recordFacadeDatagramDrop(session);
	};

	const deliverDatagram = () => {
		if (!datagramPullPending || pendingDatagrams.length === 0) return;
		const item = pendingDatagrams.shift();
		if (!item || !datagramsController) return;
		queuedBytes -= item.data.byteLength;
		datagramPullPending = false;
		try {
			const byteController =
				datagramsController as ReadableByteStreamController;
			if (
				readableType === "bytes" &&
				byteController.byobRequest &&
				byteController.byobRequest.view
			) {
				const view = byteController.byobRequest.view as Uint8Array;
				if (view.byteLength < item.data.length) {
					item.reservation?.release();
					throw new RangeError("BYOB buffer smaller than datagram size");
				}
				view.set(item.data.subarray(0, item.data.length));
				byteController.byobRequest.respond(item.data.length);
				return;
			}
			datagramsController.enqueue(
				item.data as Uint8Array<ArrayBuffer> & ArrayBufferView<ArrayBuffer>,
			);
		} finally {
			item.reservation?.release();
		}
	};

	// Subscribed at construction, so datagrams that arrive before the app starts
	// reading are queued (up to the bound) the way the native engine queues
	// them. The bound keeps a consumer that never reads from pinning the
	// connection's inbound byte budget, which streams share.
	const onArrival = (
		data: Uint8Array,
		reservation?: WasmPayloadReservation,
	) => {
		if (terminated) {
			reservation?.release();
			recordFacadeDatagramDrop(session);
			return;
		}
		pendingDatagrams.push({ data, reservation });
		queuedBytes += data.byteLength;
		while (
			pendingDatagrams.length > DATAGRAM_QUEUE_MAX_ITEMS ||
			queuedBytes > maxQueuedBytes
		) {
			dropOldest();
		}
		try {
			deliverDatagram();
		} catch (error) {
			try {
				datagramsController?.error(error);
			} catch {}
		}
	};
	session.onDatagram(onArrival, { retainReservation: true });

	// After cancel, close or failure nothing can consume a datagram. The session
	// needs a callback installed to release them on arrival: without one it
	// queues them itself and closes the session once its own byte budget is full.
	const dropUnread = (_data: Uint8Array) => {
		recordFacadeDatagramDrop(session);
	};

	const pull = (
		controller:
			| ReadableStreamDefaultController<Uint8Array>
			| ReadableByteStreamController,
	) => {
		datagramsController = controller;
		datagramPullPending = true;
		deliverDatagram();
	};

	const cancel = () => {
		terminated = true;
		releasePending();
		session.onDatagram(dropUnread);
	};

	// Bun's `UnderlyingSource` type doesn't model `type: "bytes"` sources (its
	// docs say the mode "is not currently supported"), and this package's
	// tsconfig omits the DOM lib that defines `UnderlyingByteSource`. Bun's
	// runtime does support it, so bypass the constructor's overloads here.
	const readable =
		readableType === "bytes"
			? new ReadableStream<Uint8Array>(
					{
						type: "bytes",
						start(c: ReadableByteStreamController) {
							datagramsController = c;
						},
						pull,
						cancel,
					} as unknown as object,
					{ highWaterMark: 0 },
				)
			: new ReadableStream<Uint8Array>(
					{
						start(c: ReadableStreamDefaultController<Uint8Array>) {
							datagramsController = c;
						},
						pull,
						cancel,
					},
					new CountQueuingStrategy({ highWaterMark: 0 }),
				);

	return {
		readable,
		close() {
			terminated = true;
			releasePending();
			session.onDatagram(dropUnread);
			try {
				// A BYOB read pending at close is only answered by respond(0)
				// after close(); without it the read never settles.
				const byobRequest = (
					datagramsController as ReadableByteStreamController
				)?.byobRequest;
				datagramsController?.close();
				byobRequest?.respond(0);
			} catch {}
		},
		fail(error: unknown) {
			terminated = true;
			releasePending();
			session.onDatagram(dropUnread);
			try {
				datagramsController?.error(error);
			} catch {}
		},
	};
}

export function createDatagramWritable(
	wt: WasmWebTransport,
	policy: SendPolicy,
): WritableStream<Uint8Array> {
	return new WritableStream<Uint8Array>({
		async write(chunk) {
			await wt._sendDatagramWithPolicy(chunk, policy);
		},
	});
}
