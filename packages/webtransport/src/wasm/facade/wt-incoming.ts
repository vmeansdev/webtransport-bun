import {
	E_SESSION_IDLE_TIMEOUT,
	isIdleTimeoutReason,
	type WebTransportError,
} from "../../shared/errors.js";
import type { FacadeReceiveStream } from "../../shared/facade-streams.js";
import { createW3CMappedError } from "../../shared/options/w3c-client-options.js";
import type { SendScheduler } from "../../shared/send-scheduler.js";
import type { WebTransportCloseInfo } from "../../shared/types.js";
import type { WasmSession, WasmStream } from "../api.js";
import { beginTransfer, finishTransfer } from "./incoming-transfer.js";
import type { WebTransportBidirectionalStream } from "./wt-open.js";
import { streamReadable, toBidi } from "./wt-streams.js";

function createIncomingStreamQueue<T>(
	session: WasmSession,
	convert: (stream: WasmStream) => T,
	reject: (stream: WasmStream) => void,
	startIncoming: () => void,
) {
	let controller!: ReadableStreamDefaultController<T>;
	let pullPending = false;
	let ended = false;
	const pending: WasmStream[] = [];
	let delivering = false;
	const deliver = () => {
		if (delivering) return;
		delivering = true;
		try {
			while (pullPending && !ended && pending.length) {
				const stream = pending.shift();
				if (!stream) break;
				session._idle.handOut(stream);
				let delivered = false;
				beginTransfer(stream);
				try {
					const converted = convert(stream);
					if (ended) return;
					// A conversion failure leaves the read unanswered. Only an enqueue
					// attempt consumes demand, including a refusal by a closed controller.
					pullPending = false;
					controller.enqueue(converted);
					delivered = true;
				} catch {
					if (!pullPending) return;
					continue;
				} finally {
					finishTransfer(stream, delivered);
					if (!delivered) reject(stream);
				}
				stream.resume();
			}
		} finally {
			delivering = false;
		}
	};
	const end = () => {
		ended = true;
		pullPending = false;
		for (const stream of pending) reject(stream);
		pending.length = 0;
	};
	const readable = new ReadableStream<T>(
		{
			start(c) {
				controller = c;
			},
			pull() {
				pullPending = true;
				startIncoming();
				deliver();
			},
			cancel() {
				end();
				// Cancellation can be the first interaction with either readable.
				// Subscribe now to dispose of this kind even if nobody ever pulls.
				startIncoming();
			},
		},
		new CountQueuingStrategy({ highWaterMark: 0 }),
	);
	return {
		readable,
		push(stream: WasmStream) {
			if (ended) {
				reject(stream);
				return;
			}
			pending.push(stream);
			deliver();
		},
		error(err: Error) {
			end();
			try {
				controller.error(err);
			} catch {}
		},
		close() {
			end();
			try {
				controller.close();
			} catch {}
		},
	};
}

export function wireWasmIncomingStreams(
	session: WasmSession,
	closed: Promise<WebTransportCloseInfo>,
	datagrams: { close(): void; fail(err: Error): void },
	strictW3CErrors: boolean,
	mapError: (err: unknown) => WebTransportError,
	live: Set<() => void>,
	serverRole: boolean,
	scheduler?: SendScheduler,
): {
	incomingBidirectionalStreams: ReadableStream<WebTransportBidirectionalStream>;
	incomingUnidirectionalStreams: ReadableStream<FacadeReceiveStream>;
} {
	let incomingStarted = false;
	const startIncoming = () => {
		if (incomingStarted) return;
		incomingStarted = true;
		session._onIncomingStreamWrapped((stream) => {
			(stream.bidi ? bidi : uni).push(stream);
		});
	};
	const bidi = createIncomingStreamQueue(
		session,
		(stream) => toBidi(stream, strictW3CErrors, live, scheduler),
		(stream) => {
			stream.stop(0);
			stream.reset(0);
		},
		startIncoming,
	);
	const uni = createIncomingStreamQueue(
		session,
		(stream) => streamReadable(stream, strictW3CErrors, live),
		(stream) => stream.stop(0),
		startIncoming,
	);

	closed
		.then((info) => {
			datagrams.close();
			// W3C cleanup algorithm: a clean close closes the incoming readables,
			// an abrupt end (idle timeout) errors them. The datagram readable
			// keeps closing cleanly either way, and a server session closes
			// the incoming readables too.
			if (!serverRole && isIdleTimeoutReason(info.reason)) {
				const idle = createW3CMappedError(
					E_SESSION_IDLE_TIMEOUT,
					info.reason ?? E_SESSION_IDLE_TIMEOUT,
					strictW3CErrors,
				);
				bidi.error(idle);
				uni.error(idle);
				return;
			}
			bidi.close();
			uni.close();
		})
		.catch((error: unknown) => {
			const err = mapError(error);
			datagrams.fail(err);
			bidi.error(err);
			uni.error(err);
		});
	return {
		incomingBidirectionalStreams: bidi.readable,
		incomingUnidirectionalStreams: uni.readable,
	};
}
