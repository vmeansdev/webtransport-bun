import { closeByteStream, readMayBeWaiting } from "../../shared/byte-stream.js";
import {
	diag,
	type NativeReadGroup,
	readGroupMaxEntries,
	type Sink,
	settlePull,
} from "./read-group-diag.js";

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
	value: number | Uint8Array | string | null,
): void {
	const sink = hooks.getSink(key);
	if (!sink || !sink.controller) return;
	if (sink.owner.current() === null) {
		hooks.onReleased(key);
		return;
	}
	if (typeof value === "string") {
		hooks.onFail(key, new Error(value));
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
	if (readMayBeWaiting(sink.controller)) hooks.onDemand(key, sink);
}
