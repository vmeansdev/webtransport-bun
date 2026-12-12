import { toUint8Array } from "../../shared/buffer-source.js";
import { createMonotonicDeadline } from "../../shared/deadline.js";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_STOP_SENDING,
	WebTransportError,
} from "../../shared/errors.js";
import { sessionLog } from "../client/client-log.js";
import type { WasmTransportManager } from "../manager/manager.js";
import { mapStreamWriteError } from "../manager/manager-ops.js";
import { sessionEndedError } from "../options-defaults.js";
import type { WasmSession } from "./session.js";

/** What a write or a finish reports once the peer stopped the send half. */
export function stoppedError(code: number): WebTransportError {
	return new WebTransportError(
		E_STOP_SENDING,
		`${E_STOP_SENDING}: stream stopped by peer (code ${code})`,
		{ streamErrorCode: code },
	);
}

export async function writeAllToWasmStream(
	mgr: WasmTransportManager,
	conn: number,
	source: Uint8Array,
	writeChunk: (data: Uint8Array) => number,
	getStopCode: () => number | null,
	isSessionEnded: () => boolean,
	/** Its write timeout is logged to this session's client log, if any. */
	session: WasmSession | null = null,
): Promise<void> {
	const data = toUint8Array(source);
	let owned: Uint8Array | null = null;
	let off = 0;
	let deadline = createMonotonicDeadline(
		mgr.options.limits.backpressureTimeoutMs,
	);
	let lastProgress = performance.now();
	let waited = false;
	while (off < data.length) {
		if (isSessionEnded()) throw sessionEndedError();
		const stopCode = getStopCode();
		if (stopCode !== null) throw stoppedError(stopCode);
		const view = owned ? owned.subarray(off) : data.subarray(off);
		const n = writeChunk(view);
		if (n < 0) {
			throw mapStreamWriteError(mgr, conn);
		}
		if (n > 0) {
			off += n;
			lastProgress = performance.now();
			deadline = createMonotonicDeadline(
				mgr.options.limits.backpressureTimeoutMs,
			);
		}
		if (off < data.length) {
			if (!waited) {
				waited = true;
				mgr.metrics.recordStreamWrite(session, "wait");
			}
			const remainingMs = deadline.remainingMs();
			if (remainingMs <= 0) {
				mgr.metrics.recordStreamWrite(session, "timeout");
				sessionLog(session)?.streamWriteTimeout();
				throw new WebTransportError(
					E_BACKPRESSURE_TIMEOUT,
					`${E_BACKPRESSURE_TIMEOUT}: stream write remained blocked past backpressureTimeoutMs`,
				);
			}
			if (!owned) owned = data.slice();
			await mgr.endpoint.waitForProgress(
				Math.min(50, remainingMs),
				lastProgress,
			);
		}
	}
}
