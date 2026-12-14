import {
	type SendPolicy,
	type SendScheduler,
	webIdlLongLong,
} from "./send-scheduler.js";

export interface WebTransportSendStreamStats {
	bytesWritten: number;
	bytesSent?: number;
	bytesAcknowledged?: number;
}
export interface WebTransportReceiveStreamStats {
	bytesRead?: number;
	bytesReceived?: number;
}
export interface WebTransportSendStream extends WritableStream<Uint8Array> {
	sendOrder: number;
	getStats(): Promise<WebTransportSendStreamStats>;
}
export interface FacadeReceiveStream extends ReadableStream<Uint8Array> {
	getStats(): Promise<WebTransportReceiveStreamStats>;
}

/** @internal */
export function exposeSendStream(
	stream: WritableStream<Uint8Array>,
	policy: SendPolicy,
	progress: WebTransportSendStreamStats,
	scheduler?: SendScheduler,
): WebTransportSendStream {
	Object.defineProperties(stream, {
		sendOrder: {
			configurable: true,
			get: () => policy.sendOrder,
			set: (value: unknown) => {
				policy.sendOrder = webIdlLongLong(value);
				scheduler?.reprioritize(policy);
			},
		},
		getStats: {
			configurable: true,
			writable: true,
			value: async () => ({ bytesWritten: progress.bytesWritten }),
		},
	});
	return stream as WebTransportSendStream;
}

export interface FacadeBidi {
	readable: FacadeReceiveStream;
	writable: WebTransportSendStream;
}
