import type { NativeFailure } from "./native-failure.js";
import type { GroupFeedableHandle } from "./recv/read-group.js";

/** @internal */
export type NativeBidiStreamHandle = {
	readonly id: number;
	read(): Promise<Uint8Array | NativeFailure | null>;
	/** Coalescing read (see stream-chunk-batch.ts). Optional so an override
	 * addon without it degrades to `read` instead of throwing. */
	readBatch?: (maxBytes: number) => Promise<Uint8Array | NativeFailure | null>;
	/** Cross-stream delivery feeder (read-group.ts); optional like readBatch. */
	feedReadGroup?: GroupFeedableHandle["feedReadGroup"];
	write(chunk: Buffer | Uint8Array): Promise<NativeFailure | null>;
	finish(): Promise<NativeFailure | null> | undefined;
	finishWait?: () => Promise<NativeFailure | null> | undefined;
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
/** @internal */
export type NativeSendStreamHandle = {
	readonly id: number;
	write(chunk: Buffer | Uint8Array): Promise<NativeFailure | null>;
	finish?: () => Promise<NativeFailure | null> | undefined;
	finishWait?: () => Promise<NativeFailure | null> | undefined;
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};
/** @internal */
export type NativeRecvStreamHandle = {
	readonly id: number;
	read(): Promise<Uint8Array | NativeFailure | null>;
	readBatch?: (maxBytes: number) => Promise<Uint8Array | NativeFailure | null>;
	feedReadGroup?: GroupFeedableHandle["feedReadGroup"];
	reset?: (code?: number) => void;
	stopSending?: (code?: number) => void;
	dispose?: () => void;
};

/** @internal The stream opens of a session's native handle. */
export interface NativeStreamOpener {
	createBidiStream(): Promise<NativeBidiStreamHandle | NativeFailure>;
	createUniStream(): Promise<NativeSendStreamHandle | NativeFailure>;
	/** Waits up to `ms` for a stream slot or the peer's credit.
	 * `alreadyRefused` when this open was just refused at a limit of ours, so
	 * `limitExceededCount` counts it once. */
	openBidiStreamWithin(
		ms: number,
		alreadyRefused: boolean,
	): Promise<NativeBidiStreamHandle | NativeFailure>;
	openUniStreamWithin(
		ms: number,
		alreadyRefused: boolean,
	): Promise<NativeSendStreamHandle | NativeFailure>;
}
