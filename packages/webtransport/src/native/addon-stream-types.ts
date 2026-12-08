import type { GroupFeedableHandle } from "../read-group.js";
import type { SinkCapableNativeHandle } from "../sink.js";

/** @internal */
export type NativeBidiStreamHandle = {
	readonly id: number;
	// Never-reject sentinels: string results are error codes (see
	// unwrapNativeValue) — rejected async napi calls leak handle refs.
	read(): Promise<Uint8Array | string | null>;
	/** Coalescing read (see stream-chunk-batch.ts). Optional so an override
	 * addon without it degrades to `read` instead of throwing. */
	readBatch?: (maxBytes: number) => Promise<Uint8Array | string | null>;
	/** Cross-stream delivery feeder (read-group.ts); optional like readBatch. */
	feedReadGroup?: GroupFeedableHandle["feedReadGroup"];
	write(chunk: Buffer | Uint8Array): Promise<string | null>;
	finish(): Promise<string | null> | void;
	finishWait?: () => Promise<string | null> | void;
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
/** @internal */
export type NativeSendStreamHandle = {
	readonly id: number;
	write(chunk: Buffer | Uint8Array): Promise<string | null>;
	finish?: () => Promise<string | null> | void;
	finishWait?: () => Promise<string | null> | void;
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
/** @internal */
export type NativeRecvStreamHandle = {
	readonly id: number;
	read(): Promise<Uint8Array | string | null>;
	readBatch?: (maxBytes: number) => Promise<Uint8Array | string | null>;
	feedReadGroup?: GroupFeedableHandle["feedReadGroup"];
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
