import type { WasmSession, WasmStream } from "../backend.js";
import {
	E_SESSION_IDLE_TIMEOUT,
	isIdleTimeoutReason,
	type WebTransportError,
} from "../errors.js";
import type { WebTransportCloseInfo } from "../types.js";
import { createW3CMappedError } from "../w3c-client-options.js";
import type { WebTransportBidirectionalStream } from "./wt-open.js";
import { streamReadable, toBidi } from "./wt-streams.js";

export function wireWasmIncomingStreams(
	session: WasmSession,
	closed: Promise<WebTransportCloseInfo>,
	datagrams: { close(): void; fail(err: Error): void },
	strictW3CErrors: boolean,
	mapError: (err: unknown) => WebTransportError,
): {
	incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;
	incomingUnidirectionalStreams: ReadableStream<ReadableStream<Uint8Array>>;
} {
	let bidiController!: ReadableStreamDefaultController<WebTransportBidirectionalStream>;
	let uniController!: ReadableStreamDefaultController<
		ReadableStream<Uint8Array>
	>;
	let bidiPullPending = false;
	let uniPullPending = false;
	const pendingBidi: WasmStream[] = [];
	const pendingUni: WasmStream[] = [];
	const deliverBidi = () => {
		if (!bidiPullPending || pendingBidi.length === 0) return;
		const stream = pendingBidi.shift();
		if (!stream) return;
		bidiPullPending = false;
		try {
			bidiController.enqueue(toBidi(stream, strictW3CErrors));
		} catch {
			stream.stop(0);
			stream.reset(0);
		}
	};
	const deliverUni = () => {
		if (!uniPullPending || pendingUni.length === 0) return;
		const stream = pendingUni.shift();
		if (!stream) return;
		uniPullPending = false;
		try {
			uniController.enqueue(streamReadable(stream, strictW3CErrors));
		} catch {
			stream.stop(0);
		}
	};

	let incomingStarted = false;
	const startIncoming = () => {
		if (incomingStarted) return;
		incomingStarted = true;
		session.onIncomingStream((stream) => {
			if (stream.bidi) {
				pendingBidi.push(stream);
				deliverBidi();
			} else {
				pendingUni.push(stream);
				deliverUni();
			}
		});
	};

	const incomingBidirectionalStreams =
		new ReadableStream<WebTransportBidirectionalStream>(
			{
				start(c) {
					bidiController = c;
				},
				pull() {
					bidiPullPending = true;
					startIncoming();
					deliverBidi();
				},
				cancel() {
					for (const stream of pendingBidi) {
						stream.stop(0);
						stream.reset(0);
					}
					pendingBidi.length = 0;
				},
			},
			new CountQueuingStrategy({ highWaterMark: 0 }),
		);

	const incomingUnidirectionalStreams = new ReadableStream<
		ReadableStream<Uint8Array>
	>(
		{
			start(c) {
				uniController = c;
			},
			pull() {
				uniPullPending = true;
				startIncoming();
				deliverUni();
			},
			cancel() {
				for (const stream of pendingUni) stream.stop(0);
				pendingUni.length = 0;
			},
		},
		new CountQueuingStrategy({ highWaterMark: 0 }),
	);

	closed
		.then((info) => {
			datagrams.close();
			for (const stream of pendingBidi) {
				stream.stop(0);
				stream.reset(0);
			}
			pendingBidi.length = 0;
			for (const stream of pendingUni) stream.stop(0);
			pendingUni.length = 0;
			// W3C cleanup algorithm: a clean close closes the incoming readables,
			// an abrupt end (idle timeout) errors them. The datagram readable
			// keeps closing cleanly either way.
			if (isIdleTimeoutReason(info.reason)) {
				const idle = createW3CMappedError(
					E_SESSION_IDLE_TIMEOUT,
					info.reason ?? E_SESSION_IDLE_TIMEOUT,
					strictW3CErrors,
				);
				try {
					bidiController.error(idle);
				} catch {}
				try {
					uniController.error(idle);
				} catch {}
				return;
			}
			try {
				bidiController.close();
			} catch {}
			try {
				uniController.close();
			} catch {}
		})
		.catch((error: unknown) => {
			const err = mapError(error);
			datagrams.fail(err);
			try {
				bidiController.error(err);
			} catch {}
			try {
				uniController.error(err);
			} catch {}
		});
	return { incomingBidirectionalStreams, incomingUnidirectionalStreams };
}
