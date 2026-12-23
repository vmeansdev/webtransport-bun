/** The slice of a WasmStream the sink producer drives. */
export interface WasmSinkStream {
	onData(
		cb: (
			data: Uint8Array,
			fin: boolean,
			reservation?: { release(): void },
		) => void,
		options?: { retainReservation?: boolean; wrapped?: boolean },
	): void;
	onReset(cb: (code: number) => void): void;
	/** The stream's session ended under a live recv half. */
	onSessionEnded(cb: () => void): void;
	pause(): void;
	resume(): void;
	stop(code: number): void;
}

export interface CapturedWasmChunk {
	data: Uint8Array;
	fin: boolean;
	reservation?: { release(): void };
}
