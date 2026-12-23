import { toUint8Array } from "../../shared/buffer-source.js";
import { teardownStreamErrorCode } from "../../shared/errors.js";
import {
	exposeSendStream,
	type WebTransportSendStream,
} from "../../shared/facade-streams.js";
import { withW3CBrowserName } from "../../shared/options/w3c-client-options.js";
import type { SendPolicy, SendScheduler } from "../../shared/send-scheduler.js";
import { sessionWritable } from "../../shared/session-writable.js";
import type { WasmStream } from "../api.js";

/**
 * Wrap a `WasmStream` as a WHATWG `WritableStream`. `write` resolves only once
 * EVERY byte is accepted by the QUIC send buffer.
 */
export function streamWritable(
	stream: WasmStream,
	strictW3CErrors: boolean,
	scheduler?: SendScheduler,
	policy: SendPolicy = { groupId: 0, sendOrder: 0 },
	onBytesSent?: (bytes: number) => void,
): WebTransportSendStream {
	const progress = { bytesWritten: 0 };
	const named = (error: unknown) => withW3CBrowserName(error, strictW3CErrors);
	const writable = sessionWritable(
		stream,
		stream._sessionEndedBeforeTakeover,
		strictW3CErrors,
		{
			write(chunk) {
				// Taken by underlying bytes once, before any length arithmetic. No
				// copy: the sink's write promise stays pending until writeAll has
				// handed every byte to the engine (which snapshots before yielding).
				const bytes = toUint8Array(chunk);
				const length = bytes.byteLength;
				const run = async () => {
					try {
						await stream.writeAll(bytes);
					} catch (error) {
						throw named(error);
					}
					progress.bytesWritten += length;
					onBytesSent?.(length);
				};
				if (scheduler) {
					return scheduler.enqueue(policy, run);
				}
				return run();
			},
			// Resolves once the peer acknowledged the FIN, as on native.
			async close() {
				try {
					await stream.finish();
				} catch (error) {
					throw named(error);
				}
			},
			abort(reason) {
				const { code, error } = teardownStreamErrorCode(reason);
				stream.reset(code);
				if (error) throw error;
			},
		},
	);
	return exposeSendStream(writable, policy, progress, scheduler);
}
