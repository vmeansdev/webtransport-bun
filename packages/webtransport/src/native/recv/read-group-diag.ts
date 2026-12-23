import type { NativeFailure } from "../native-failure.js";
/**
 * Cross-stream batched receive delivery, the JavaScript half (the native half
 * and the reasoning are in crates/core/src/read_group.rs).
 *
 * By default, every server-accepted incoming readable this process builds is
 * fed by one process-level read group: each stream's handle runs a native
 * feeder, one pump awaits the group's `next()` — one crossing for whatever
 * every stream had queued — and demultiplexes the entries into each stream's
 * web readable. The consumer's `read()` resolves
 * on the JS thread exactly as before, so a stamp taken there means what it
 * always meant.
 *
 * The lever is ON by default; `WEBTRANSPORT_STREAM_READ_GROUP=0` turns it
 * off, and then this module builds nothing and every readable pulls the addon
 * directly (native-readable.ts), as does every readable when the addon has
 * no group. Client-side readables always pull directly.
 *
 * Backpressure is demand, exactly as on the direct pull: a feeder may make
 * one read per pull the consumer has outstanding (one byte of credit per
 * pull, re-granted by the next pull), and one more after each chunk a
 * waiting read took, because Bun pulls a byte stream once for several
 * waiting reads and never again after serving one (read-group-run.ts
 * `onDemand`). So at most one chunk is read ahead of the consumer; it waits
 * in the readable's queue still charged to the native receive budgets
 * (`maxQueuedBytesGlobal` / `PerSession` / `PerStream`), which keep the
 * reservation of a handle's last read until its next read begins or the
 * handle is released. Everything a stalled reader has not asked for beyond
 * that chunk stays in the transport, under QUIC flow control and the same
 * budgets. What the group saves is unchanged: every stream whose read
 * completed while the event loop was busy crosses in one `next()`
 * resolution.
 */

import type { ByteController, NativeReadableOwner } from "./native-readable.js";
import type { StreamBatchDiagnostics } from "./stream-chunk-batch.js";

const READ_GROUP_ENV = "WEBTRANSPORT_STREAM_READ_GROUP";

/** Credit for one outstanding pull: one byte admits exactly one native read
 * (the feeder reads while its credit is positive; a read spends its length). */
export const DEMAND_CREDIT = 1;
/** Entries one `next()` may return. Native also caps a crossing at 1 MiB of
 * payload and releases each entry's buffer and reservation as soon as its
 * JavaScript copy exists (read_group.rs `GROUP_CROSSING_MAX_BYTES`). */
const READ_GROUP_MAX_ENTRIES = 4096;
export let readGroupMaxEntries = READ_GROUP_MAX_ENTRIES;

/** Tests: shrink `next()` batches so a teardown crosses batch boundaries. */
export function setReadGroupMaxEntriesForTests(entries: number): void {
	readGroupMaxEntries = Math.max(1, Math.floor(entries));
}
/** Feeder keys are u32; 0 is never used. */
export const MAX_KEY = 0xffff_ffff;

/** A detached sink can still have a live feeder, and a feeder can end
 * before its last queued entry reaches an attached sink. */
export function readGroupKeyAvailable(
	key: number,
	sinks: ReadonlyMap<number, unknown>,
	feeding: ReadonlySet<number>,
): boolean {
	return !sinks.has(key) && !feeding.has(key);
}

/**
 * The read group is on unless the knob is exactly `0`.
 * Unset, empty, whitespace-padded and all other values keep it on.
 */
export function parseReadGroupEnabled(raw: string | undefined): boolean {
	return raw !== "0";
}

// Read once, like the batch knob: delivery shape never changes mid-process.
export const readGroupEnabled = parseReadGroupEnabled(
	process.env[READ_GROUP_ENV],
);

/** The addon's group, as this module needs it. */
export type NativeReadGroup = {
	readonly id: number;
	next(
		maxEntries: number,
	): Promise<Array<number | Uint8Array | NativeFailure | null> | null>;
	/** Create `key`'s native credit before its feeder is started; throws if
	 * the key is still live. */
	prepare(key: number, credit: number): void;
	grant(key: number, bytes: number): void;
	cancel(key: number): void;
	wake(): void;
	close(): void;
	/** Monotonic count of data entries the batched read produced. */
	readonly batchedEntries?: number;
	/** Monotonic count of every data entry the feeders produced. */
	readonly dataEntries?: number;
	/** Entries / payload bytes queued natively and not yet drained, and keys
	 * prepared or feeding (diagnostics and tests). */
	readonly queued?: number;
	readonly queuedBytes?: number;
	readonly liveKeys?: number;
};

/** A receive handle that can feed a group. */
export type GroupFeedableHandle = {
	feedReadGroup?: (
		groupId: number,
		key: number,
		maxBytes: number,
	) => Promise<NativeFailure | null | undefined>;
};

/**
 * The group's crossing instrument, the read-group twin of the batch
 * diagnostics in stream-chunk-batch.ts: how many `next()` crossings carried
 * entries, and how many entries and bytes they carried. Always on — four
 * additions per crossing — so a harness never has to ask whether it was.
 */
export type ReadGroupDiagnostics = {
	/** `next()` resolutions that carried at least one entry. */
	crossings: number;
	entries: number;
	/** Entries that carried stream bytes (one per feeder batch). */
	dataEntries: number;
	/** EOF and error-code entries. */
	terminalEntries: number;
	bytes: number;
	/** Data entries the native feeders produced with the batched read. */
	batchedEntries: number;
	/** Every data entry the native feeders produced, counted on the same
	 * (native) side and in the same window as `batchedEntries`. */
	nativeDataEntries: number;
	/** The largest single data entry: V-K's bound on a knob-off cell. */
	maxEntryBytes: number;
	maxEntriesPerCrossing: number;
	meanEntriesPerCrossing: number;
};

let batchedBaseline = 0;
let nativeDataBaseline = 0;
let since = 0;

type NativeCountersProvider = () => {
	nativeBatchedEntries(): number;
	nativeDataEntries(): number;
} | null;
let activePumpProvider: NativeCountersProvider | null = null;
export function setActivePumpProvider(fn: NativeCountersProvider | null): void {
	activePumpProvider = fn;
}
function nativeBatchedEntries(): number {
	return activePumpProvider?.()?.nativeBatchedEntries() ?? 0;
}

function nativeDataEntries(): number {
	return activePumpProvider?.()?.nativeDataEntries() ?? 0;
}

export const diag = {
	crossings: 0,
	entries: 0,
	dataEntries: 0,
	terminalEntries: 0,
	bytes: 0,
	maxEntryBytes: 0,
	maxEntriesPerCrossing: 0,
};

export function readGroupDiagnosticsSnapshot(): ReadGroupDiagnostics {
	return {
		...diag,
		batchedEntries: nativeBatchedEntries() - batchedBaseline,
		nativeDataEntries: nativeDataEntries() - nativeDataBaseline,
		meanEntriesPerCrossing:
			diag.crossings > 0 ? diag.entries / diag.crossings : 0,
	};
}

/**
 * The group's per-stream deliveries in the batch counter's shape, so a
 * harness grades a group-fed cell with the same falsifiers (layer agreement,
 * knob provenance) it grades a direct one with. Each data entry is one
 * stream-level chunk — exactly what one `readStreamChunk` data crossing is on
 * the direct path; only the JS-thread crossing that carries it differs, and
 * that is `crossings` in {@link readGroupDiagnosticsSnapshot}.
 *
 * `batchedCrossings` is decided on one side, in one window: the native
 * feeders count both their batched entries and all their data entries, and
 * only if the two agree exactly (every entry fed in the window was batched)
 * does the shape report every delivered entry as batched; otherwise it
 * reports the native batched count, which a knob-off cell needs to be 0 and
 * a knob-on cell cannot then pass. Comparing the native count with the
 * JS-side dispatch count instead would mix two windows offset by whatever was
 * fed before the reset and dispatched after it.
 */
export function readGroupAsStreamBatchDiagnostics(): StreamBatchDiagnostics {
	const snap = readGroupDiagnosticsSnapshot();
	const elapsedMs = since > 0 ? Math.max(0, performance.now() - since) : 0;
	const everyFedEntryBatched =
		snap.nativeDataEntries > 0 &&
		snap.batchedEntries === snap.nativeDataEntries;
	return {
		dataCrossings: snap.dataEntries,
		terminalCrossings: snap.terminalEntries,
		batchedCrossings: everyFedEntryBatched
			? snap.dataEntries
			: snap.batchedEntries,
		bytes: snap.bytes,
		meanBytesPerCrossing:
			snap.dataEntries > 0 ? snap.bytes / snap.dataEntries : 0,
		maxBatchBytes: snap.maxEntryBytes,
		elapsedMs,
		crossingsPerSecond:
			elapsedMs > 0
				? ((snap.dataEntries + snap.terminalEntries) * 1000) / elapsedMs
				: 0,
	};
}

/** Start a fresh measurement window (a probe calls this at phase start). */
export function resetReadGroupDiagnostics(): void {
	batchedBaseline = nativeBatchedEntries();
	nativeDataBaseline = nativeDataEntries();
	since = performance.now();
	diag.crossings = 0;
	diag.entries = 0;
	diag.dataEntries = 0;
	diag.terminalEntries = 0;
	diag.bytes = 0;
	diag.maxEntryBytes = 0;
	diag.maxEntriesPerCrossing = 0;
}

export type Sink = {
	/** The stream's key in the group, allocated when its feeder starts. */
	key: number;
	owner: NativeReadableOwner;
	controller: ByteController | null;
	/** The feeder starts on the first pull, never at attach. */
	started: boolean;
	/** Credit the feeder has been allowed in total, and bytes it delivered:
	 * `granted - delivered > 0` means a read is outstanding. */
	granted: number;
	delivered: number;
	/** The session ended while a read was outstanding: the feeder reads on,
	 * granted a read after every chunk, to the stream's end. */
	draining?: boolean;
	/** Settles the pending pull once its read is answered (data, EOF, error
	 * or detach), so the stream calls pull again for a read still waiting —
	 * the same promise-returning pull the direct readable uses. */
	wake: (() => void) | null;
};

/** Whether the session's end leaves `sink` draining: its feeder had a read
 * outstanding, so it reads on to the stream's end (marked here). */
export function startDrain(sink: Sink): boolean {
	if (
		sink.draining ||
		!sink.started ||
		sink.granted <= sink.delivered ||
		sink.owner.releasedError?.() === undefined
	)
		return false;
	sink.draining = true;
	return true;
}

export function settlePull(sink: Sink): void {
	const wake = sink.wake;
	sink.wake = null;
	wake?.();
}

/** A pull: a read is outstanding (the owner's `onPullStart`) until the
 * pump answers it (`onPullEnd`, see {@link settlePull}). */
export function pullAnswered(sink: Sink): Promise<void> {
	const { onPullStart, onPullEnd } = sink.owner;
	onPullStart?.();
	return new Promise<void>((resolve) => {
		sink.wake = onPullEnd
			? () => {
					resolve();
					onPullEnd();
				}
			: resolve;
	});
}
