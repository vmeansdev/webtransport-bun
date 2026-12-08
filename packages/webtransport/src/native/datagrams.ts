import { DATAGRAM_BATCH_MAX } from "../datagram-batch.js";
import { E_INTERNAL, unwrapNativeVoid, WebTransportError } from "../errors.js";
import type { ErrorCode } from "../types.js";
import type { NativeSessionHandle } from "./addon-types.js";
import { isSessionCloseError } from "./error-helpers.js";

const DATAGRAM_BATCH_ENV = "WEBTRANSPORT_DATAGRAM_BATCH";
/**
 * Unsupported internal knob, not public API (docs/OPERATIONS.md,
 * "Unsupported tuning knobs"): it only arms the counters, and the counters are
 * readable through `__TESTING__.datagramBatchDiagnosticsSnapshotForTests()`
 * alone — the same unstable seam every excluded surface uses.
 */
const DATAGRAM_BATCH_DIAGNOSTICS_ENV =
	"WEBTRANSPORT_DATAGRAM_BATCH_DIAGNOSTICS";
/** @internal */
export const DEFAULT_DATAGRAM_BATCH = 64;
/** @internal */
export const MAX_DATAGRAM_BATCH = DATAGRAM_BATCH_MAX;
/** @internal */
export const DATAGRAM_BATCH_MISMATCH_MESSAGE =
	"E_INTERNAL: native addon/JavaScript version mismatch; rebuild the matching prebuild";

/**
 * Resolve the datagram batch size from its raw environment value.
 *
 * Anything that is not a plain decimal integer — empty, non-numeric,
 * fractional, exponential, hex, Infinity — is "invalid" and falls back to the
 * default. Values that *are* decimal integers are clamped into `0..256`, so a
 * negative request means 0 (the legacy one-at-a-time path) rather than the
 * default.
 */
/** @internal */
export function parseDatagramBatchSize(raw: string | undefined): number {
	if (raw === undefined) return DEFAULT_DATAGRAM_BATCH;
	const trimmed = raw.trim();
	if (!/^[+-]?\d+$/.test(trimmed)) return DEFAULT_DATAGRAM_BATCH;
	const value = Number(trimmed);
	// Not redundant with the regex: a decimal-integer string long enough to
	// overflow a double (309+ digits) matches it and still converts to
	// Infinity, which the spec classifies as invalid rather than as a clamp.
	if (!Number.isFinite(value)) return DEFAULT_DATAGRAM_BATCH;
	if (value <= 0) return 0;
	return value > MAX_DATAGRAM_BATCH ? MAX_DATAGRAM_BATCH : value;
}

// Both knobs are read exactly once, here, so a process cannot change delivery
// shape halfway through a session's lifetime.
/** @internal */
export const datagramBatchSize = parseDatagramBatchSize(
	process.env[DATAGRAM_BATCH_ENV],
);
/** @internal */
export const datagramBatchDiagnosticsEnabled =
	process.env[DATAGRAM_BATCH_DIAGNOSTICS_ENV] === "1";

/** @internal */
export type DatagramBatchDiagnostics = {
	legacyReadCalls: number;
	batchReadCalls: number;
	materializedItems: number;
	yieldedItems: number;
	maxBatchSize: number;
	meanBatchSize: number;
	abandonedItems: number;
};

const datagramBatchCounters = {
	legacyReadCalls: 0,
	batchReadCalls: 0,
	materializedItems: 0,
	yieldedItems: 0,
	maxBatchSize: 0,
	abandonedItems: 0,
};

/** @internal */
export function datagramBatchDiagnosticsSnapshot(): DatagramBatchDiagnostics {
	const c = datagramBatchCounters;
	return {
		legacyReadCalls: c.legacyReadCalls,
		batchReadCalls: c.batchReadCalls,
		materializedItems: c.materializedItems,
		yieldedItems: c.yieldedItems,
		maxBatchSize: c.maxBatchSize,
		meanBatchSize:
			c.batchReadCalls > 0 ? c.materializedItems / c.batchReadCalls : 0,
		abandonedItems: c.abandonedItems,
	};
}

/** What the native non-parking send returns when the byte budget is full. */
const DATAGRAM_SEND_WOULD_BLOCK = "E_WOULD_BLOCK";

/**
 * Escape hatch back to a native promise per datagram
 * (`WEBTRANSPORT_DATAGRAM_SEND_SYNC=0`), read once at module load like the
 * other native-path knobs. It exists to make the host-loop reference class
 * reproducible on demand: with the promise-free send off, an echo server under
 * overload can again outlive its own `close()`.
 */
const datagramSyncSendEnabled =
	process.env.WEBTRANSPORT_DATAGRAM_SEND_SYNC !== "0";

/**
 * Send without handing JavaScript a native promise.
 *
 * An async N-API call is not free on the host side: napi-rs backs every promise
 * it returns with a ThreadsafeFunction, and a live TSFN is a reference on the
 * event loop that the addon cannot see or count — the Rust future finishing and
 * that reference being released are two different events. A datagram that has
 * queue budget does not need any of it, so it takes the synchronous call and
 * never creates the reference; only a send that must wait falls back.
 *
 * Returns true when the datagram is queued and the caller is done, false when
 * the caller must fall back to the parking send. A real failure throws, exactly
 * as the parking path's error envelope does.
 */
/** @internal */
export function sendDatagramWithoutPromise(
	handle: Pick<NativeSessionHandle, "trySendDatagram">,
	payload: Buffer | Uint8Array,
): boolean {
	if (!datagramSyncSendEnabled) return false;
	const trySend = handle.trySendDatagram;
	if (typeof trySend !== "function") return false;
	const code = trySend.call(handle, payload);
	if (code === DATAGRAM_SEND_WOULD_BLOCK) return false;
	unwrapNativeVoid(code);
	return true;
}

/** @internal */
export type DatagramSource = Pick<NativeSessionHandle, "readDatagram"> & {
	readDatagramBatch?: (max: number) => Promise<Uint8Array[] | null>;
};

/** @internal */
export type DatagramIterator = (
	handle: DatagramSource,
	isClosed: () => boolean,
	batchSize: number,
	mapError: (err: unknown) => unknown,
) => AsyncGenerator<Uint8Array, void, undefined>;

function datagramBatchMismatchError(): WebTransportError {
	return new WebTransportError(
		E_INTERNAL as ErrorCode,
		DATAGRAM_BATCH_MISMATCH_MESSAGE,
	);
}

/**
 * The production incoming-datagram loop for both native session classes.
 *
 * `batchSize === 0` keeps the legacy one-call-per-datagram path; anything else
 * uses the batched N-API call and drains the returned array fully before asking
 * for the next one. Session-close failures end the iteration like an EOF, which
 * is what both callers did before batching existed.
 */
const iterateIncomingDatagrams: DatagramIterator = async function* (
	handle,
	isClosed,
	batchSize,
	mapError,
) {
	if (batchSize === 0) {
		while (!isClosed()) {
			let datagram: Uint8Array | null;
			try {
				datagram = await handle.readDatagram();
			} catch (err) {
				if (isSessionCloseError(err)) return;
				throw mapError(err);
			}
			if (!datagram) return;
			yield datagram;
		}
		return;
	}
	const readBatch = handle.readDatagramBatch;
	if (typeof readBatch !== "function") throw datagramBatchMismatchError();
	while (!isClosed()) {
		let batch: Uint8Array[] | null;
		try {
			batch = await readBatch.call(handle, batchSize);
		} catch (err) {
			if (isSessionCloseError(err)) return;
			throw mapError(err);
		}
		if (!batch || batch.length === 0) return;
		for (const datagram of batch) yield datagram;
	}
};

/**
 * Counter-carrying twin of {@link iterateIncomingDatagrams}. It is a separate
 * generator rather than a flag inside the production one so that the disabled
 * case has no diagnostic branch at all in its per-item path.
 */
const iterateIncomingDatagramsInstrumented: DatagramIterator = async function* (
	handle,
	isClosed,
	batchSize,
	mapError,
) {
	const counters = datagramBatchCounters;
	if (batchSize === 0) {
		while (!isClosed()) {
			let datagram: Uint8Array | null;
			try {
				counters.legacyReadCalls++;
				datagram = await handle.readDatagram();
			} catch (err) {
				if (isSessionCloseError(err)) return;
				throw mapError(err);
			}
			if (!datagram) return;
			counters.materializedItems++;
			counters.yieldedItems++;
			yield datagram;
		}
		return;
	}
	const readBatch = handle.readDatagramBatch;
	if (typeof readBatch !== "function") throw datagramBatchMismatchError();
	while (!isClosed()) {
		let batch: Uint8Array[] | null;
		try {
			counters.batchReadCalls++;
			batch = await readBatch.call(handle, batchSize);
		} catch (err) {
			if (isSessionCloseError(err)) return;
			throw mapError(err);
		}
		if (!batch || batch.length === 0) return;
		counters.materializedItems += batch.length;
		if (batch.length > counters.maxBatchSize)
			counters.maxBatchSize = batch.length;
		let delivered = 0;
		try {
			for (const datagram of batch) {
				delivered++;
				counters.yieldedItems++;
				yield datagram;
			}
		} finally {
			counters.abandonedItems += batch.length - delivered;
		}
	}
};

// Selected once, at module initialization — never per generator and never per
// item. Task 7's floor benchmark imports this same binding.
/** @internal */
export const createIncomingDatagramIterator: DatagramIterator =
	datagramBatchDiagnosticsEnabled
		? iterateIncomingDatagramsInstrumented
		: iterateIncomingDatagrams;

// ---------------------------------------------------------------------------
// Server session implementation
// ---------------------------------------------------------------------------
