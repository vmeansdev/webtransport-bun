import { expect, test } from "bun:test";
import { nodeReadableToWebReadable } from "../../src/native/facade/web-streams-node.js";
import { BidiStream } from "../../src/native/streams/stream-bidi.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";

test("a direct bidi send failure resets only the sender, except during session closure", async () => {
	for (const code of ["E_STREAM_RESET", "E_SESSION_CLOSED"]) {
		const resets: number[] = [];
		const stops: number[] = [];
		let reads = 0;
		const stream = new BidiStream({
			handleId: 7,
			nativeHandle: {
				read: async () => (++reads === 1 ? Uint8Array.of(23, 42) : null),
				write: async () => code,
				reset: (n: number) => resets.push(n),
				stopSending(n: number) {
					stops.push(n);
				},
				dispose() {},
			},
		});
		stream.on("error", () => {});
		const readable = nodeReadableToWebReadable(stream, undefined, false, false);
		const error = await withTimeout(
			new Promise<unknown>((resolve) => {
				stream.write(Uint8Array.of(7), resolve);
			}),
			1000,
			"direct send failure",
		);
		expect(error).toMatchObject({ code });
		expect(resets).toEqual(code === "E_SESSION_CLOSED" ? [] : [0]);
		expect(stops, "failed write leaves receive side running").toEqual([]);
		if (code === "E_STREAM_RESET") {
			const reader = readable.getReader();
			try {
				const result = await readWithTimeout(
					reader,
					1000,
					"read after send failure",
				);
				expect(result.done).toBe(false);
				expect(result.value).toEqual(Uint8Array.of(23, 42));
			} finally {
				reader.releaseLock();
			}
		}
		const cancel = withTimeout(readable.cancel(), 1000, "cancel receive side");
		if (code === "E_SESSION_CLOSED")
			await expect(cancel).rejects.toMatchObject({ code });
		else await cancel;
		stream.destroy();
	}
});
