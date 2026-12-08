import {
	type GroupFeedableHandle,
	type NativeReadGroup,
	parseReadGroupEnabled,
	type ReadGroupDiagnostics,
	readGroupAsStreamBatchDiagnostics,
	readGroupDiagnosticsSnapshot,
	readGroupEnabled,
	resetReadGroupDiagnostics,
	setActivePumpProvider,
	setReadGroupMaxEntriesForTests,
} from "./native/read-group-diag.js";
import { ReadGroupPump } from "./native/read-group-pump.js";
import {
	createNativeByteReadable,
	type NativeReadableOwner,
} from "./native-readable.js";

export {
	type GroupFeedableHandle,
	type NativeReadGroup,
	parseReadGroupEnabled,
	type ReadGroupDiagnostics,
	ReadGroupPump,
	readGroupAsStreamBatchDiagnostics,
	readGroupDiagnosticsSnapshot,
	resetReadGroupDiagnostics,
	setReadGroupMaxEntriesForTests,
};

let processPump: ReadGroupPump | null = null;
/** Readables built on the direct pull while the group was active, because
 * their handle had no `feedReadGroup`. */
let directFallbacks = 0;
let groupFactory: (() => NativeReadGroup) | null = null;

/** The addon loader registers the native group constructor here. */
export function configureReadGroup(
	factory: (() => NativeReadGroup) | null,
): void {
	groupFactory = factory;
}

/**
 * The readable for a native-backed incoming stream: group-fed unless the knob
 * is off (`WEBTRANSPORT_STREAM_READ_GROUP=0`) or the addon or handle lacks the
 * group, a direct pull otherwise.
 */
export function createIncomingReadable(
	handle: GroupFeedableHandle,
	owner: NativeReadableOwner,
): ReadableStream<Uint8Array> {
	if (!readGroupEnabled || !groupFactory) {
		return createNativeByteReadable(owner);
	}
	if (!handle.feedReadGroup) {
		// Counted, not silent: a handle from an addon without the feeder.
		directFallbacks++;
		return createNativeByteReadable(owner);
	}
	processPump ??= new ReadGroupPump(groupFactory());
	return processPump.attach(handle, owner);
}

/**
 * `enabled` is the knob; `active` is whether the group is actually in use —
 * false when the loaded addon has no `StreamReadGroup`, which leaves every
 * readable on the direct pull. A harness or test that expects the group
 * checks `active`, never `enabled` alone.
 */
export function readGroupConfig(): Readonly<{
	enabled: boolean;
	active: boolean;
}> {
	return Object.freeze({
		enabled: readGroupEnabled,
		active: readGroupEnabled && groupFactory !== null,
	});
}

/** The process pump's live state (tests): attached streams, running native
 * feeders, and bytes crossed but not yet taken by a reader. */
export function readGroupStateSnapshot(): {
	attached: number;
	feeding: number;
	heldBytes: number;
	nativeQueued: number;
	nativeQueuedBytes: number;
	nativeLiveKeys: number;
	directFallbacks: number;
} {
	const native = processPump?.nativeQueue();
	return {
		attached: processPump?.size ?? 0,
		feeding: processPump?.feeding ?? 0,
		heldBytes: processPump?.heldBytes() ?? 0,
		nativeQueued: native?.queued ?? 0,
		nativeQueuedBytes: native?.queuedBytes ?? 0,
		nativeLiveKeys: native?.liveKeys ?? 0,
		directFallbacks,
	};
}

setActivePumpProvider(() => processPump);
