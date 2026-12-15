import type { ByteController } from "./byte-stream.js";
import type {
	FacadeReceiveStream,
	WebTransportReceiveStreamStats,
} from "./facade-streams.js";

// A zero-HWM byte controller reports the negative of its queued bytes.
// Keep only a running balance. Never retain a payload or a completed reader.
export class ReceiveProgress {
	#read = 0;
	#queued = 0;
	#singleChunk = false;
	#manual = false;
	#unknown = false;
	#cancelKnown = false;
	#source?: ByteController;
	#sample() {
		const source = this.#source;
		if (!source || this.#manual) return;
		if (source.byobRequest) this.#unknown = true;
		const size = source.desiredSize;
		if (size === null) return;
		// A zero-HWM default controller can hold just one chunk if a pending
		// read releases its lock. Its desiredSize counts chunks, not bytes.
		const left =
			this.#singleChunk && size < 0 ? this.#queued : Math.max(0, -size);
		this.delivered(Math.max(0, this.#queued - left));
		this.#queued = left;
	}
	private delivered(n: number) {
		this.#read += n;
	}
	controller(source: ByteController, singleChunk = false): ByteController {
		this.#singleChunk = singleChunk;
		this.#source = source;
		const stats = this;
		return {
			get byobRequest() {
				return source.byobRequest;
			},
			get desiredSize() {
				return source.desiredSize;
			},
			enqueue(chunk) {
				stats.#sample();
				const n = chunk.byteLength;
				source.enqueue(chunk);
				if (!stats.#manual) stats.#queued += n;
				stats.#sample();
			},
			close() {
				stats.#sample();
				source.close();
			},
			error(error) {
				stats.#sample();
				stats.#source = undefined;
				source.error(error);
			},
		};
	}
	cancelled() {
		// The Streams cancellation algorithm has already discarded the queue.
		if (!this.#cancelKnown && !this.#manual && this.#queued)
			this.#unknown = true;
		this.#source = undefined;
	}
	attach(stream: ReadableStream<Uint8Array>): FacadeReceiveStream {
		const progress = this;
		const getReader = stream.getReader;
		const cancel = stream.cancel;
		const beforeCancel = () => {
			progress.#sample();
			progress.#cancelKnown = true;
		};
		Object.defineProperties(stream, {
			getStats: {
				configurable: true,
				writable: true,
				value: async (): Promise<WebTransportReceiveStreamStats> => {
					progress.#sample();
					return progress.#unknown ? {} : { bytesRead: progress.#read };
				},
			},
			cancel: {
				configurable: true,
				writable: true,
				value: function (this: typeof stream, ...args: unknown[]) {
					if (this === stream && !stream.locked) beforeCancel();
					return Reflect.apply(cancel, this, args);
				},
			},
			getReader: {
				configurable: true,
				writable: true,
				value: function (this: typeof stream, ...args: unknown[]) {
					const reader = Reflect.apply(getReader, this, args);
					if (this !== stream) return reader;
					progress.#sample();
					const byob =
						typeof ReadableStreamBYOBReader !== "undefined" &&
						reader instanceof ReadableStreamBYOBReader;
					progress.#manual = byob;
					const { read, cancel, releaseLock } = reader;
					let active = true;
					Object.defineProperties(reader, {
						read: {
							configurable: true,
							writable: true,
							value: function (this: unknown, ...args: unknown[]) {
								const promise = Reflect.apply(read, this, args) as Promise<
									{ done: false; value: ArrayBufferView } | { done: true }
								>;
								if (active && this === reader) {
									if (byob) {
										// A partial pull-into can empty the queue before min or element
										// alignment is satisfied. Count only the fulfilled view.
										void promise.then(
											(result) => {
												if (!result.done)
													progress.#read += result.value.byteLength;
											},
											() => {},
										);
									} else progress.#sample();
								}
								return promise;
							},
						},
						cancel: {
							configurable: true,
							writable: true,
							value: function (this: unknown, ...args: unknown[]) {
								if (active && this === reader) beforeCancel();
								return Reflect.apply(cancel, this, args);
							},
						},
						releaseLock: {
							configurable: true,
							writable: true,
							value: function (this: unknown) {
								const result = Reflect.apply(releaseLock, this, []);
								if (active && this === reader) {
									active = false;
									if (byob) {
										progress.#queued = Math.max(
											0,
											-(progress.#source?.desiredSize ?? 0),
										);
										progress.#manual = false;
									} else progress.#sample();
								}
								return result;
							},
						},
					});
					return reader;
				},
			},
		});
		return stream as FacadeReceiveStream;
	}
}
