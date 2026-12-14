import { expect, test } from "bun:test";
import { BidiStream } from "../../src/native/streams/stream-bidi.js";
import { nodeReadableToWebReadable } from "../../src/native/facade/web-streams-node.js";
import { withTimeout } from "../helpers/harness.js";
test("a direct bidi send failure resets only the sender, except during session closure", async () => {
	for (const code of ["E_STREAM_RESET", "E_SESSION_CLOSED"]) {
		const resets: number[] = [];
		const stream = new BidiStream({
			handleId: 7,
			nativeHandle: {
				read: async () => null,
				write: async () => code,
				reset: (n: number) => resets.push(n),
				stopSending() {},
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
		const cancel = withTimeout(readable.cancel(), 1000, "cancel receive side");
		if (code === "E_SESSION_CLOSED")
			await expect(cancel).rejects.toMatchObject({ code });
		else await cancel;
		stream.destroy();
	}
});
