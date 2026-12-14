import type { Writer } from "./session-end-writers.js";

const DEFAULT_CHUNK = 256 * 1024;
const PENDING_MS = 1000;

// The first write to stall can finish while a different stream is still
// progressing. Require one quiet interval shared by every outstanding write.
export function blockAll(
	writers: readonly Writer[],
	chunkBytes: number = DEFAULT_CHUNK,
): Promise<Promise<unknown>[]> {
	return new Promise((resolve, reject) => {
		if (chunkBytes < DEFAULT_CHUNK || !Number.isSafeInteger(chunkBytes))
			throw new Error("invalid block size");
		if (!writers.length) throw new Error("no writers to block");
		const pending: Promise<unknown>[] = [];
		const maxWrites = Math.floor((400 * DEFAULT_CHUNK) / chunkBytes);
		let stopped = false;
		let quiet: ReturnType<typeof setTimeout>;
		const deadline = setTimeout(
			() => fail(new Error("writers did not block within 15s")),
			15_000,
		);

		function stop() {
			stopped = true;
			clearTimeout(quiet);
			clearTimeout(deadline);
		}
		function fail(reason: unknown) {
			if (stopped) return;
			stop();
			reject(reason);
		}
		function write(writer: Writer, index: number, count: number) {
			if (stopped) return;
			if (count >= maxWrites) {
				fail(new Error(`${writer.name}: never blocked`));
				return;
			}
			try {
				const p = writer.write(new Uint8Array(chunkBytes));
				pending[index] = p;
				p.then(() => write(writer, index, count + 1), fail);
				clearTimeout(quiet);
				quiet = setTimeout(() => {
					stop();
					resolve(pending);
				}, PENDING_MS);
			} catch (error) {
				fail(error);
			}
		}
		for (const [index, writer] of writers.entries()) write(writer, index, 0);
	});
}
