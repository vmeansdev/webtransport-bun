import {
	FLAG_CLOCK_WALL,
	FLAG_DROP_NEWEST,
	FLAG_FRAMING,
	FLAG_PRODUCER_NOTIFIES,
	type StreamSinkFraming,
} from "./sink-layout.js";

/** Flags for a wasm-producer ring with the given options. */
export function wasmRingFlags(
	framing: StreamSinkFraming | null,
	dropNewest: boolean,
	wallClock: boolean,
): number {
	let flags = FLAG_PRODUCER_NOTIFIES;
	if (framing) flags |= FLAG_FRAMING;
	if (dropNewest) flags |= FLAG_DROP_NEWEST;
	if (wallClock) flags |= FLAG_CLOCK_WALL;
	return flags;
}

/**
 * Incremental length-prefix deframer — the TS twin of the Rust `Deframer`.
 * Whole frames inside a chunk come back as subarray views of that chunk;
 * frames split across chunks are staged and copied.
 */
export class FrameCutter {
	readonly #framing: Required<
		Pick<
			StreamSinkFraming,
			"headerBytes" | "lengthOffset" | "lengthWidth" | "maxFrameBytes"
		>
	> & { littleEndian: boolean; lengthIncludesHeader: boolean };
	#staging: number[] = [];

	constructor(framing: StreamSinkFraming) {
		const { headerBytes, lengthOffset, lengthWidth, maxFrameBytes } = framing;
		if (headerBytes < 1 || headerBytes > 64) {
			throw new Error("E_SINK_BAD_OPTIONS: framing headerBytes must be 1..=64");
		}
		if (![1, 2, 4, 8].includes(lengthWidth)) {
			throw new Error(
				"E_SINK_BAD_OPTIONS: framing lengthWidth must be 1, 2, 4, or 8",
			);
		}
		if (lengthOffset + lengthWidth > headerBytes) {
			throw new Error(
				"E_SINK_BAD_OPTIONS: framing length field does not fit in the header",
			);
		}
		if (maxFrameBytes < headerBytes) {
			throw new Error(
				"E_SINK_BAD_OPTIONS: framing maxFrameBytes is smaller than the header",
			);
		}
		this.#framing = {
			headerBytes,
			lengthOffset,
			lengthWidth,
			maxFrameBytes,
			littleEndian: framing.endianness !== "be",
			lengthIncludesHeader: framing.lengthIncludesHeader !== false,
		};
	}

	get pendingBytes(): number {
		return this.#staging.length;
	}

	#frameLen(header: ArrayLike<number>): number {
		const f = this.#framing;
		let value = 0;
		if (f.littleEndian) {
			for (let i = f.lengthWidth - 1; i >= 0; i--) {
				value = value * 256 + (header[f.lengthOffset + i] ?? 0);
			}
		} else {
			for (let i = 0; i < f.lengthWidth; i++) {
				value = value * 256 + (header[f.lengthOffset + i] ?? 0);
			}
		}
		const total = f.lengthIncludesHeader ? value : f.headerBytes + value;
		// Only eight-byte lengths can exceed the exact range of a JS number.
		// Recover the wire value for diagnostics before staging any payload.
		if (!Number.isSafeInteger(total)) {
			let exact = 0n;
			for (let i = 0; i < f.lengthWidth; i++) {
				const index =
					f.lengthOffset + (f.littleEndian ? f.lengthWidth - 1 - i : i);
				exact = exact * 256n + BigInt(header[index] ?? 0);
			}
			if (!f.lengthIncludesHeader) exact += BigInt(f.headerBytes);
			throw new Error(
				`E_SINK_FRAME_FAULT: frame of ${exact} bytes exceeds the safe integer range`,
			);
		}
		if (f.lengthIncludesHeader && value < f.headerBytes) {
			throw new Error(
				`E_SINK_FRAME_FAULT: claimed length ${value} is shorter than the ${f.headerBytes} byte header`,
			);
		}
		if (total > f.maxFrameBytes) {
			throw new Error(
				`E_SINK_FRAME_FAULT: frame of ${total} bytes exceeds maxFrameBytes ${f.maxFrameBytes}`,
			);
		}
		return total;
	}

	/** Feed one chunk; returns the completed frames, header included. */
	push(chunk: Uint8Array): Uint8Array[] {
		const f = this.#framing;
		const out: Uint8Array[] = [];
		let cursor = 0;
		while (this.#staging.length > 0) {
			if (this.#staging.length < f.headerBytes) {
				const want = f.headerBytes - this.#staging.length;
				const take = Math.min(want, chunk.length - cursor);
				for (let i = 0; i < take; i++)
					this.#staging.push(chunk[cursor + i] ?? 0);
				cursor += take;
				if (this.#staging.length < f.headerBytes) return out;
				continue;
			}
			const total = this.#frameLen(this.#staging);
			const want = total - this.#staging.length;
			const take = Math.min(want, chunk.length - cursor);
			for (let i = 0; i < take; i++) this.#staging.push(chunk[cursor + i] ?? 0);
			cursor += take;
			if (this.#staging.length < total) return out;
			out.push(Uint8Array.from(this.#staging));
			this.#staging = [];
		}
		for (;;) {
			const rest = chunk.length - cursor;
			if (rest < f.headerBytes) break;
			const total = this.#frameLen(chunk.subarray(cursor));
			if (rest < total) break;
			out.push(chunk.subarray(cursor, cursor + total));
			cursor += total;
		}
		if (cursor < chunk.length) {
			for (let i = cursor; i < chunk.length; i++)
				this.#staging.push(chunk[i] ?? 0);
		}
		return out;
	}
}
