import { expect, test } from "bun:test";
import { nativeToWebTransportLike } from "../../src/native/facade/webtransport-like-native.js";
import { wasmToWebTransportLike } from "../../src/wasm/facade/webtransport-like-wasm.js";
import { nextWithTimeout, withTimeout } from "../helpers/harness.js";

function single<T>(item: T) {
	return new ReadableStream<T>({
		start(controller) {
			controller.enqueue(item);
			controller.close();
		},
	});
}

async function checkReader<T>(
	source: ReadableStream<T>,
	values: AsyncIterable<T>,
	item: T,
	early: boolean,
) {
	const iter = values[Symbol.asyncIterator]();
	expect(source.locked).toBe(false);
	const first = await nextWithTimeout(iter, 1000, "first item");
	expect(first.done).toBe(false);
	if (item instanceof Uint8Array) expect(first.value).toEqual(item);
	else expect(first.value).toBe(item);
	expect(source.locked).toBe(true);
	if (early) {
		if (!iter.return) throw Error("missing iterator cleanup");
		await withTimeout(iter.return(), 1000, "release reader");
	} else
		expect((await nextWithTimeout(iter, 1000, "end of stream")).done).toBe(
			true,
		);
	expect(source.locked).toBe(false);
}

for (const [name, adapt] of [
	["native", nativeToWebTransportLike],
	["wasm", wasmToWebTransportLike],
] as const) {
	for (const early of [false, true])
		test(`${name} adapter forwards payloads and releases readers on ${early ? "return" : "EOF"}`, async () => {
			const data = Uint8Array.of(7, 9);
			const uni = single(data);
			const outgoing = new WritableStream<Uint8Array>();
			const bidi = { readable: uni, writable: outgoing };
			const sent: Uint8Array[] = [];
			const closes: unknown[] = [];
			const stats = {
				bytesSent: 11,
				packetsSent: 2,
				bytesReceived: 31,
				packetsReceived: 4,
			};
			const base = {
				ready: Promise.resolve(),
				closed: Promise.resolve({ closeCode: 37, reason: "peer" }),
				close: (arg: unknown) => closes.push(arg),
				datagrams: {
					readable: single(data),
					writable: new WritableStream<Uint8Array>({
						write(chunk) {
							sent.push(chunk);
						},
					}),
				},
				incomingUnidirectionalStreams: single(uni),
				incomingBidirectionalStreams: single(bidi),
				createBidirectionalStream: async () => bidi,
				createUnidirectionalStream: async () => outgoing,
				getStats: async () => stats,
			};
			const view = adapt(base as never);
			expect(view.ready).toBe(base.ready);
			expect(await view.closed).toEqual({ code: 37, reason: "peer" });
			expect(await view.createBidirectionalStream()).toBe(bidi);
			expect(await view.createUnidirectionalStream()).toBe(outgoing);
			await checkReader(
				base.datagrams.readable,
				view.incomingDatagrams(),
				data,
				early,
			);
			await checkReader(
				base.incomingBidirectionalStreams,
				view.incomingBidirectionalStreams(),
				bidi,
				early,
			);
			await checkReader(
				base.incomingUnidirectionalStreams,
				view.incomingUnidirectionalStreams(),
				uni,
				early,
			);
			await view.sendDatagram(data);
			await view.sendDatagram(Uint8Array.of(5));
			expect(sent.map((v) => Array.from(v))).toEqual([[7, 9], [5]]);
			expect(await view.getStats?.()).toEqual(stats);
			let failure: unknown;
			try {
				view.close({ code: -1 });
			} catch (error) {
				failure = error;
			}
			expect(failure).toMatchObject({ code: "E_INVALID_ARGUMENT" });
			expect(closes).toEqual([]);
			view.close({ code: 41, reason: "local" });
			expect(closes).toEqual([{ closeCode: 41, reason: "local" }]);
		});
	test(`${name} adapter keeps connection failure on ready and releases a failed reader`, async () => {
		const error = new Error("failed");
		const readable = new ReadableStream<Uint8Array>({
			start(c) {
				c.error(error);
			},
		});
		const view = adapt({
			ready: Promise.reject(error),
			closed: Promise.reject(error),
			datagrams: { readable },
		} as never);
		await expect(view.ready).rejects.toBe(error);
		expect(await view.closed).toEqual({ code: 0, reason: "" });
		await expect(
			nextWithTimeout(
				view.incomingDatagrams()[Symbol.asyncIterator](),
				1000,
				"failed read",
			),
		).rejects.toBe(error);
		expect(readable.locked).toBe(false);
	});
}
test("native adapter fills missing byte and packet counters", async () => {
	const view = nativeToWebTransportLike({
		closed: Promise.resolve({}),
		getStats: async () => ({}),
	} as never);
	expect(await view.getStats?.()).toEqual({
		bytesSent: 0,
		bytesReceived: 0,
		packetsSent: 0,
		packetsReceived: 0,
	});
});
