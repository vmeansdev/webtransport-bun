/**
 * The controller of a WHATWG readable byte stream, as the facades of both
 * engines drive it. Bun's `UnderlyingSource` type does not model
 * `type: "bytes"`, hence a structural type of the members used.
 */
export type ByteController = {
	enqueue(chunk: Uint8Array): void;
	close(): void;
	error(err: unknown): void;
	readonly desiredSize: number | null;
	readonly byobRequest?: { respond(bytesWritten: number): void } | null;
};

/**
 * Close a byte stream, completing a BYOB read that is waiting on it: a byte
 * source must answer a pending pull-into with `respond(0)` after `close()`,
 * or that read never settles.
 */
export function closeByteStream(controller: ByteController): void {
	controller.close();
	controller.byobRequest?.respond(0);
}

/**
 * @internal After `enqueue`, whether another read may still be waiting. With
 * `highWaterMark: 0` a chunk a waiting read took leaves the queue empty
 * (`desiredSize` 0); a chunk nobody waited for sits in it (negative). Bun pulls
 * a byte stream once for several waiting reads and does not pull again after
 * serving one, so a source must keep serving while this holds.
 */
export function readMayBeWaiting(controller: ByteController): boolean {
	return (controller.desiredSize ?? -1) >= 0;
}
