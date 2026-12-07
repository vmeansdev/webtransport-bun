/**
 * Main-thread side of the native stream sink (RFC_STREAM_SINK §3).
 *
 * `openReadSinkOnNativeHandle` allocates the SharedArrayBuffer ring, opens
 * the sink on a raw native stream handle, and returns the StreamSinkHandle
 * whose `buffer`/`descriptor` the application posts to its Worker (where a
 * SinkReader consumes it). Native latency isolation applies to the native
 * backend only; see docs/OPERATIONS.md "Sizing the JS read side".
 */

import {
	isPlainOptionsObject,
	optionKeys,
	unknownOptionError,
} from "./options.js";
import {
	FLAG_CLOCK_WALL,
	OFF_DROPPED_BYTES,
	OFF_DROPPED_RECORDS,
	OFF_HIGH_WATER,
	SINK_DATA_OFFSET,
	type SinkTaskStateName,
	type StreamSinkDescriptor,
	type StreamSinkFraming,
	TASK_STATE_NAMES,
} from "./sink-layout.js";

/** @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
export interface StreamSinkOptions {
	/** Ring data-region size in bytes; power of two. Default 4 MiB. */
	ringBytes?: number;
	/**
	 * 'block' (default): a full ring parks the native reader and QUIC flow
	 * control throttles the sender — lossless. 'drop-newest': the wire is
	 * never blocked; losses are counted and disclosed as 'drops' records.
	 */
	overflow?: "block" | "drop-newest";
	/** Cut per-message records out of a length-prefixed protocol. */
	framing?: StreamSinkFraming;
	/** Record timestamp domain. Default 'monotonic'. */
	clock?: "monotonic" | "wall";
	/** Block-mode stall deadline (consumer heartbeat frozen). Default 5000. */
	backpressureTimeoutMs?: number;
	/** Drop-newest liveness deadline. Default off. */
	idleTimeoutMs?: number;
}

const STREAM_SINK_OPTION_KEYS = optionKeys<StreamSinkOptions>()([
	"ringBytes",
	"overflow",
	"framing",
	"clock",
	"backpressureTimeoutMs",
	"idleTimeoutMs",
]);
const STREAM_SINK_FRAMING_KEYS = optionKeys<StreamSinkFraming>()([
	"headerBytes",
	"lengthOffset",
	"lengthWidth",
	"endianness",
	"lengthIncludesHeader",
	"maxFrameBytes",
]);

/** @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
export interface StreamSinkStats {
	bytesIn: number;
	records: number;
	droppedRecords: number;
	droppedBytes: number;
	ringHighWater: number;
	pendingPartialBytes: number;
	state: SinkTaskStateName;
}

/** @experimental Native stream sink (RFC_STREAM_SINK); may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces"). */
export interface StreamSinkHandle {
	/** Post to the consuming Worker together with `descriptor` (shared). */
	readonly buffer: SharedArrayBuffer;
	readonly descriptor: StreamSinkDescriptor;
	stats(): StreamSinkStats;
	/**
	 * Stop the sink task, await its exit, and release the native buffer
	 * reference. Idempotent. The terminal record (E_SINK_CLOSED unless the
	 * stream already ended) is committed to the ring before this resolves.
	 */
	close(): Promise<void>;
}

/** The napi sink surface both recv handle classes expose. */
export interface SinkCapableNativeHandle {
	openReadSink(
		sab: Uint8Array,
		options: Record<string, unknown>,
	): Record<string, unknown> | string;
	sinkCloseBegin(): boolean;
	sinkWaitExit(timeoutMs: number): Promise<boolean>;
	sinkReleaseBuffer(): boolean;
	sinkStats():
		| {
				bytesIn: number;
				records: number;
				pendingPartialBytes: number;
				taskState: number;
				exited: boolean;
		  }
		| null
		| undefined;
}

const DEFAULT_RING_BYTES = 4 * 1024 * 1024;
const MIN_RING_BYTES = 64 * 1024;
const MAX_RING_BYTES = 1 << 30;
const CLOSE_WAIT_MS = 10_000;

export function normalizeRingBytes(requested: number | undefined): number {
	const wanted = requested ?? DEFAULT_RING_BYTES;
	if (!Number.isFinite(wanted) || wanted <= 0) {
		throw new Error("E_SINK_BAD_OPTIONS: ringBytes must be a positive number");
	}
	const clamped = Math.min(
		MAX_RING_BYTES,
		Math.max(MIN_RING_BYTES, Math.ceil(wanted)),
	);
	// Round up to a power of two: the ring mask arithmetic requires it.
	return 2 ** Math.ceil(Math.log2(clamped));
}

/** Longest timer either backend can arm (`setTimeout`'s 2^31-1 ms ceiling). */
const MAX_SINK_TIMEOUT_MS = 0x7fff_ffff;

/**
 * Reject every malformed `openReadSink` option with `E_SINK_BAD_OPTIONS`,
 * before any buffer is allocated or native code is reached. Both the native
 * and the wasm sink call it, so an option means the same thing on both and is
 * never silently coerced (an unknown `overflow` must not quietly become
 * lossless blocking, a negative timeout must not quietly disable a deadline).
 */
export function validateStreamSinkOptions(opts: unknown): void {
	const bad = (msg: string): never => {
		throw new Error(`E_SINK_BAD_OPTIONS: ${msg}`);
	};
	if (opts === undefined) return;
	if (!isPlainOptionsObject(opts)) bad("options must be an object");
	const unknownKey = unknownOptionError(opts, STREAM_SINK_OPTION_KEYS);
	if (unknownKey !== null) bad(unknownKey);
	const o = opts as Record<string, unknown>;
	if (
		o.ringBytes !== undefined &&
		(typeof o.ringBytes !== "number" ||
			!Number.isFinite(o.ringBytes) ||
			o.ringBytes <= 0)
	)
		bad("ringBytes must be a positive number");
	if (
		o.overflow !== undefined &&
		o.overflow !== "block" &&
		o.overflow !== "drop-newest"
	)
		bad(`overflow must be "block" or "drop-newest", got ${String(o.overflow)}`);
	if (o.clock !== undefined && o.clock !== "monotonic" && o.clock !== "wall")
		bad(`clock must be "monotonic" or "wall", got ${String(o.clock)}`);
	const integerMs = (key: string, min: number): void => {
		const v = o[key];
		if (
			v !== undefined &&
			(typeof v !== "number" ||
				!Number.isInteger(v) ||
				v < min ||
				v > MAX_SINK_TIMEOUT_MS)
		)
			bad(`${key} must be an integer ${min}..${MAX_SINK_TIMEOUT_MS}`);
	};
	// A zero stall deadline has no meaning (native would replace it with the
	// default); zero idle deadline is the documented "off".
	integerMs("backpressureTimeoutMs", 1);
	integerMs("idleTimeoutMs", 0);
	const framing = o.framing;
	// Only an absent `framing` means "no framing": an explicit `null` is a
	// wrong type like any other, not a synonym for omitted.
	if (framing === undefined) return;
	if (!isPlainOptionsObject(framing)) bad("framing must be an object");
	const unknownFramingKey = unknownOptionError(
		framing,
		STREAM_SINK_FRAMING_KEYS,
		"framing",
	);
	if (unknownFramingKey !== null) bad(unknownFramingKey);
	const f = framing as Record<string, unknown>;
	// These cross into `u32` N-API fields; range rules beyond that (header
	// size, width fit, frame cap) stay with the native and wasm cutters.
	for (const key of ["headerBytes", "lengthOffset", "maxFrameBytes"] as const) {
		const value = f[key];
		if (
			typeof value !== "number" ||
			!Number.isInteger(value) ||
			value < 0 ||
			value > 0xffff_ffff
		)
			bad(`framing.${key} must be an integer 0..4294967295`);
	}
	if (![1, 2, 4, 8].includes(f.lengthWidth as number))
		bad("framing.lengthWidth must be 1, 2, 4, or 8");
	if (
		f.endianness !== undefined &&
		f.endianness !== "le" &&
		f.endianness !== "be"
	)
		bad(`framing.endianness must be "le" or "be", got ${String(f.endianness)}`);
	if (
		f.lengthIncludesHeader !== undefined &&
		typeof f.lengthIncludesHeader !== "boolean"
	)
		bad("framing.lengthIncludesHeader must be a boolean");
}

export function openReadSinkOnNativeHandle(
	native: SinkCapableNativeHandle,
	opts: StreamSinkOptions = {},
): StreamSinkHandle {
	validateStreamSinkOptions(opts);
	const ringBytes = normalizeRingBytes(opts.ringBytes);
	const framing = opts.framing ?? null;
	const sab = new SharedArrayBuffer(SINK_DATA_OFFSET + ringBytes);
	const view = new Uint8Array(sab);
	const result = native.openReadSink(view, {
		dataCapacity: ringBytes,
		dropNewest: opts.overflow === "drop-newest",
		wallClock: opts.clock === "wall",
		framing: framing
			? {
					headerBytes: framing.headerBytes,
					lengthOffset: framing.lengthOffset,
					lengthWidth: framing.lengthWidth,
					bigEndian: framing.endianness === "be",
					lengthIncludesHeader: framing.lengthIncludesHeader ?? true,
					maxFrameBytes: framing.maxFrameBytes,
				}
			: undefined,
		backpressureTimeoutMs: opts.backpressureTimeoutMs,
		idleTimeoutMs: opts.idleTimeoutMs,
	});
	if (typeof result === "string") {
		throw new Error(result);
	}
	const info = result as {
		dataCapacity: number;
		flags: number;
		monotonicAnchorUs: number;
		wallAnchorUs: number;
	};
	const descriptor: StreamSinkDescriptor = {
		version: 1,
		dataCapacity: info.dataCapacity,
		flags: info.flags,
		clock: (info.flags & FLAG_CLOCK_WALL) !== 0 ? "wall" : "monotonic",
		monotonicAnchorUs: info.monotonicAnchorUs,
		wallAnchorUs: info.wallAnchorUs,
		framing,
	};
	const dv = new DataView(sab);
	let closed = false;
	let closing: Promise<void> | null = null;
	return {
		buffer: sab,
		descriptor,
		stats(): StreamSinkStats {
			const nativeStats = native.sinkStats?.();
			return {
				bytesIn: nativeStats?.bytesIn ?? 0,
				records: nativeStats?.records ?? 0,
				droppedRecords: Number(dv.getBigUint64(OFF_DROPPED_RECORDS, true)),
				droppedBytes: Number(dv.getBigUint64(OFF_DROPPED_BYTES, true)),
				ringHighWater: dv.getUint32(OFF_HIGH_WATER, true),
				pendingPartialBytes: nativeStats?.pendingPartialBytes ?? 0,
				state:
					nativeStats == null
						? "closed"
						: (TASK_STATE_NAMES[nativeStats.taskState] ?? "closed"),
			};
		},
		close(): Promise<void> {
			if (closed) return Promise.resolve();
			// Concurrent callers share one attempt; a later call after an
			// attempt that could not confirm the task's exit starts a new one.
			closing ??= (async () => {
				try {
					native.sinkCloseBegin();
					await native.sinkWaitExit(CLOSE_WAIT_MS);
				} finally {
					// False means the task had not exited, so the buffer is
					// still pinned and the sink is not closed yet.
					closed = native.sinkReleaseBuffer();
					closing = null;
				}
			})();
			return closing;
		},
	};
}
