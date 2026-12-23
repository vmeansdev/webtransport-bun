import { closeByteStream, readMayBeWaiting } from "../../shared/byte-stream.js";
import { streamBatchConfig } from "./stream-chunk-batch.js";
import {
	DEMAND_CREDIT,
	diag,
	type GroupFeedableHandle,
	type NativeReadGroup,
	readGroupMaxEntries,
	type Sink,
	settlePull,
} from "./read-group-diag.js";
import { isNativeFailure, type NativeFailure } from "../native-failure.js";

export type ReadGroupPumpHooks = {
	group: NativeReadGroup;
	isActive: () => boolean;
	getSink: (key: number) => Sink | undefined;
	onReleased: (key: number) => void;
	onDetach: (key: number) => Sink | undefined;
	onFail: (key: number, err: unknown, stopFeeder?: boolean) => void;
	/** A read was served and another may still wait: grant it a read. */
	onDemand: (key: number, sink: Sink) => void;
	onDone: () => void;
};

export async function runReadGroupPump(
	hooks: ReadGroupPumpHooks,
): Promise<void> {
	try {
		while (hooks.isActive()) {
			const batch = await hooks.group.next(readGroupMaxEntries);
			if (batch === null) break;
			const entries = batch.length >> 1;
			if (entries > 0) {
				diag.crossings++;
				diag.entries += entries;
				if (entries > diag.maxEntriesPerCrossing) {
					diag.maxEntriesPerCrossing = entries;
				}
			}
			for (let i = 0; i + 1 < batch.length; i += 2) {
				const value = batch[i + 1] ?? null;
				if (value instanceof Uint8Array) {
					diag.dataEntries++;
					diag.bytes += value.byteLength;
					if (value.byteLength > diag.maxEntryBytes) {
						diag.maxEntryBytes = value.byteLength;
					}
				} else {
					diag.terminalEntries++;
				}
				const key = batch[i] as number;
				try {
					dispatchEntry(hooks, key, value);
				} catch (err) {
					hooks.onFail(key, err, value instanceof Uint8Array);
				}
			}
		}
	} finally {
		hooks.onDone();
	}
}

function dispatchEntry(
	hooks: ReadGroupPumpHooks,
	key: number,
	value: number | Uint8Array | NativeFailure | null,
): void {
	const sink = hooks.getSink(key);
	if (!sink || !sink.controller) return;
	if (sink.owner.current() === null) {
		hooks.onReleased(key);
		return;
	}
	if (isNativeFailure(value)) {
		hooks.onFail(key, value);
		return;
	}
	if (value === null) {
		hooks.onDetach(key);
		sink.owner.onEnd();
		closeByteStream(sink.controller);
		return;
	}
	if (typeof value === "number") return;
	if (value.byteLength === 0) return;
	sink.delivered += value.byteLength;
	sink.owner.onBytes?.(value.byteLength);
	sink.controller.enqueue(value);
	settlePull(sink);
	// Bun pulls a byte stream once for several waiting reads and not again
	// after serving one, so a read may wait without a pull to ask for it.
	if (sink.draining || readMayBeWaiting(sink.controller))
		hooks.onDemand(key, sink);
}

/**
 * Start one stream's native feeder with the first pull's demand (one read).
 * A feeder that cannot start, or ends with a failure, fails the stream.
 */
export function launchFeeder(opts: {
	group: NativeReadGroup;
	feeding: Set<number>;
	key: number;
	handle: GroupFeedableHandle;
	feed: NonNullable<GroupFeedableHandle["feedReadGroup"]>;
	fail: (err: unknown) => void;
}): void {
	const { group, feeding, key, handle, feed, fail } = opts;
	try {
		group.prepare(key, DEMAND_CREDIT);
	} catch (err) {
		fail(err);
		return;
	}
	feeding.add(key);
	let fed: Promise<NativeFailure | null | undefined>;
	try {
		// The batch knob carries: 0 (off) makes the feeder loop `read()`, a
		// budget makes it loop `readBatch(budget)`, the same chunks the direct
		// readable's `readStreamChunk` would cross.
		fed = feed.call(handle, group.id, key, streamBatchConfig().batchBytes);
	} catch (err) {
		// Forget the prepared key: no feeder will claim it.
		group.cancel(key);
		feeding.delete(key);
		fail(err);
		return;
	}
	fed.then(
		(failure) => {
			feeding.delete(key);
			if (failure) fail(failure);
		},
		(err: unknown) => {
			feeding.delete(key);
			fail(err);
		},
	);
}
