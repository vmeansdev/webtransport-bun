import { expect, test } from "bun:test";
import { Readable, Writable } from "node:stream";
import { nodeReadableToWebReadable } from "../../src/native/facade/web-streams-node.js";
import { nodeWritableToWebWritable } from "../../src/native/facade/web-streams-node-writable.js";
import {
	WT_STOP_SENDING,
	WT_WRITE_ERROR,
} from "../../src/native/streams/stream-common.js";
import { DirectSocketsUdpTransport } from "../../src/wasm/transport/direct-sockets.js";
import { getUDPSocket } from "../../src/wasm/transport/direct-sockets-socket.js";
import { readWithTimeout, withTimeout } from "../helpers/harness.js";
import { nativeFailure } from "../helpers/native-failure.js";

test("Node fallback forwards bytes, reports read sizes and closes at EOF", async () => {
	const sizes: number[] = [];
	const readable = nodeReadableToWebReadable(
		Readable.from([Uint8Array.of(3), Uint8Array.of(4, 5).buffer]),
		(n) => sizes.push(n),
	);
	expect(await readable.getStats()).toEqual({ bytesRead: 0 });
	const reader = readable.getReader();
	let consumed = 0;
	for (const data of [[3], [4, 5]]) {
		const item = await readWithTimeout(reader, 1000, "fallback bytes");
		expect(item.done).toBe(false);
		expect(item.value).toEqual(Uint8Array.from(data));
		consumed += data.length;
		expect(await readable.getStats(), "fallback delivery count").toEqual({
			bytesRead: consumed,
		});
	}
	expect((await readWithTimeout(reader, 1000, "fallback EOF")).done).toBe(true);
	expect(sizes).toEqual([1, 2]);
	expect(await readable.getStats()).toEqual({ bytesRead: 3 });
});
test("Node fallback forwards a stream read failure", async () => {
	const source = new Readable({
		read() {
			this.destroy(nativeFailure("E_STREAM_RESET: reset"));
		},
	});
	const reader = nodeReadableToWebReadable(source).getReader();
	await expect(readWithTimeout(reader, 1000, "reset")).rejects.toMatchObject({
		code: "E_STREAM_RESET",
	});
});

for (const code of [21, -1])
	test(`cancelling a Node reader tears down with code ${code < 0 ? 0 : code}`, async () => {
		const calls: number[] = [];
		const source = Object.assign(new Readable({ read() {} }), {
			[WT_STOP_SENDING](n: number) {
				calls.push(n);
			},
		});
		const reader = nodeReadableToWebReadable(source).getReader();
		const result = withTimeout(reader.cancel(code), 1000, "cancel reader");
		if (code < 0)
			await expect(result).rejects.toMatchObject({
				code: "E_INVALID_ARGUMENT",
			});
		else await result;
		expect(calls).toEqual([code < 0 ? 0 : code]);
		expect(source.destroyed).toBe(true);
	});
for (const recorded of [true, false])
	for (const op of ["write", "close"])
		test(`destroyed Node ${op} preserves ${recorded ? "stored cause" : "reset fallback"}`, async () => {
			const target = new Writable({
				write(_chunk, _encoding, callback) {
					callback();
				},
			});
			if (recorded)
				Object.assign(target, {
					[WT_WRITE_ERROR]: () => nativeFailure("E_SESSION_CLOSED"),
				});
			const writer = nodeWritableToWebWritable(target).getWriter();
			target.destroy();
			await expect(
				withTimeout(
					op === "write" ? writer.write(Uint8Array.of(1)) : writer.close(),
					1000,
					"destroyed writer",
				),
			).rejects.toMatchObject({
				code: recorded ? "E_SESSION_CLOSED" : "E_STREAM_RESET",
			});
		});

for (const connected of [true, false])
	test.serial(
		`Direct Sockets routes ${connected ? "fixed" : "per-packet"} peer and waits for capacity`,
		async () => {
			const host = globalThis as { UDPSocket?: unknown };
			const saved = Object.getOwnPropertyDescriptor(host, "UDPSocket");
			const ready = Promise.withResolvers<void>();
			const packet = Promise.withResolvers<unknown>();
			const sent = Promise.withResolvers<unknown>();
			let controller!: ReadableStreamDefaultController<unknown>;
			const readable = new ReadableStream({
				start(c) {
					controller = c;
				},
			});
			const bindings: object[] = [];
			let writes = 0;
			try {
				delete host.UDPSocket;
				expect(getUDPSocket).toThrow(/UDPSocket is unavailable/);
				host.UDPSocket = class {
					constructor(settings: object) {
						bindings.push(settings);
					}
					opened = Promise.resolve({
						localPort: 8888,
						readable,
						writable: {
							getWriter: () => ({
								desiredSize: 0,
								ready: ready.promise,
								async write(value: unknown) {
									writes++;
									sent.resolve(value);
								},
								async abort() {},
								releaseLock() {},
							}),
						},
					});
					async close() {}
				};
				const socket = await (connected
					? DirectSocketsUdpTransport.connect("::1", 443)
					: DirectSocketsUdpTransport.bind("0.0.0.0", 0));
				try {
					expect(socket.localPort).toBe(connected ? undefined : 8888);
					expect(
						Object.hasOwn(bindings[0]!, "localPort"),
						"ephemeral port key omitted",
					).toBe(false);
					expect(bindings).toEqual([
						connected
							? { remoteAddress: "::1", remotePort: 443 }
							: { localAddress: "0.0.0.0" },
					]);
					socket.onPacket((data, source) => packet.resolve({ data, source }));
					controller.enqueue(undefined);
					const data = Uint8Array.of(1, 2);
					controller.enqueue({
						data,
						remoteAddress: "127.0.0.1",
						remotePort: 7000,
					});
					expect(
						await withTimeout(packet.promise, 1000, "UDP packet"),
						"original incoming datagram",
					).toEqual({
						data: Uint8Array.of(1, 2),
						source: connected
							? { address: "::1", port: 443 }
							: { address: "127.0.0.1", port: 7000 },
					});
					socket.send(data, { address: "127.0.0.1", port: 7000 });
					await Promise.resolve();
					expect(writes).toBe(0);
					ready.resolve();
					expect(await withTimeout(sent.promise, 1000, "UDP send")).toEqual(
						connected
							? { data: Uint8Array.of(1, 2) }
							: {
									data: Uint8Array.of(1, 2),
									remoteAddress: "127.0.0.1",
									remotePort: 7000,
								},
					);
					if (connected) controller.close();
					else controller.error(Error("socket ended"));
					await Bun.sleep(1);
					expect(readable.locked).toBe(false);
					expect(writes, "one UDP submission").toBe(1);
				} finally {
					ready.resolve();
					await withTimeout(socket.close(), 1000, "UDP close");
				}
			} finally {
				if (saved) Object.defineProperty(host, "UDPSocket", saved);
				else delete host.UDPSocket;
			}
		},
	);

test("Node fallback excludes queued bytes after a pending reader releases its lock", async () => {
	// Bun 1.3.14 reports ERR_STREAM_RELEASE_LOCK, newer Bun reports TypeError.
	// Use the host's unwrapped reader as the oracle, never an arbitrary rejection.
	const host = new ReadableStream<Uint8Array>().getReader();
	const hostRead = readWithTimeout(host, 2000, "host pending read").catch(
		(error: unknown) => error,
	);
	host.releaseLock();
	const expected = await hostRead;
	if (!(expected instanceof TypeError))
		expect(expected).toMatchObject({
			name: "AbortError",
			code: "ERR_STREAM_RELEASE_LOCK",
		});
	const signature = (error: unknown) => {
		if (!(error instanceof Error)) throw Error("expected reader release error");
		return [error.name, error.message, Reflect.get(error, "code")];
	};
	for (const action of ["cancel", "read", "pipe"]) {
		let started!: () => void;
		const pulling = new Promise<void>((resolve) => {
			started = resolve;
		});
		let offered!: () => void;
		const buffered = new Promise<void>((resolve) => {
			offered = resolve;
		});
		const source = new Readable({
			read() {
				started();
			},
		});
		const stream = nodeReadableToWebReadable(source, () => offered());
		const abandoned = stream.getReader();
		const pending = readWithTimeout(abandoned, 2000, "abandoned read");
		const rejected = pending.catch((error: unknown) => error);
		await withTimeout(pulling, 1000, "fallback pull started");
		abandoned.releaseLock();
		expect(signature(await rejected)).toEqual(signature(expected));
		source.push(Buffer.from([3, 5, 7]));
		source.push(null);
		await withTimeout(buffered, 1000, "fallback offered bytes");
		expect(
			await stream.getStats(),
			"released reader received no bytes",
		).toEqual({ bytesRead: 0 });
		if (action === "cancel") {
			await withTimeout(stream.cancel(), 1000, "discard fallback");
			expect(await stream.getStats()).toEqual({ bytesRead: 0 });
			continue;
		}
		if (action === "pipe") {
			const received: number[] = [];
			await withTimeout(
				stream.pipeTo(
					new WritableStream({
						write(chunk) {
							received.push(...chunk);
						},
					}),
				),
				1000,
				"pipe fallback",
			);
			expect(received).toEqual([3, 5, 7]);
		} else {
			const next = stream.getReader();
			const item = await readWithTimeout(next, 1000, "replacement reader");
			expect(Array.from(item.value ?? [])).toEqual([3, 5, 7]);
			expect(await stream.getStats()).toEqual({ bytesRead: 3 });
			expect((await readWithTimeout(next, 1000, "replacement EOF")).done).toBe(
				true,
			);
		}
		expect(await stream.getStats()).toEqual({ bytesRead: 3 });
	}
});
