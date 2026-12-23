import { expect, test } from "bun:test";
import { WasmStream } from "../../src/wasm/api.js";

for (const wrapped of [false, true])
	test(
		"WASM data activity belongs to the application, wrapped=" + wrapped,
		() => {
			const stream = new WasmStream({} as never, 1, 7, false, true);
			const seen: number[] = [];
			stream._activity.at = -1;
			stream.onData((bytes) => seen.push(...bytes), { wrapped });
			expect(stream._activity.at === -1).toBe(wrapped);
			stream._activity.at = -2;
			stream._pushData(Uint8Array.of(3), false);
			expect(seen).toEqual([3]);
			expect(stream._activity.at === -2).toBe(wrapped);
		},
	);

import { Readable } from "node:stream";
import { nodeReadableToWebReadable } from "../../src/native/facade/web-streams-node.js";
import { WT_DIRECT_READ_OWNER } from "../../src/native/streams/stream-common.js";
import { StreamActivity } from "../../src/shared/stream-idle.js";
import { readWithTimeout } from "../helpers/harness.js";
import {
	ownerFor,
	scriptedHandle,
	tick,
} from "../helpers/native-readable-setup.js";

test("direct application read stays engaged only while waiting", async () => {
	const h = scriptedHandle();
	const o = ownerFor(h.handle);
	const node = Object.assign(new Readable(), {
		[WT_DIRECT_READ_OWNER]: () => o.owner,
	});
	const activity = new StreamActivity(node);
	const reader = nodeReadableToWebReadable(node).getReader();
	const pending = readWithTimeout(reader, 1000, "waiting for EOF");
	await tick();
	expect(h.inFlight).toBe(1);
	expect(activity.idle(performance.now() + 1000, 1)).toBe(false);
	h.settle(null);
	expect((await pending).done).toBe(true);
	await tick();
	expect(activity.idle(performance.now() + 1000, 1)).toBe(true);
	node.destroy();
});
