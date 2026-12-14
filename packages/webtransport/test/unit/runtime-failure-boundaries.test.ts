import { expect, test } from "bun:test";
import {
	copyFileSync,
	cpSync,
	mkdirSync,
	mkdtempSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import {
	type ByteController,
	createNativeByteReadable,
	settleReleased,
} from "../../src/native/recv/native-readable.js";
import { SendStream } from "../../src/native/streams/stream-send.js";
import { reportSessionCallbackError } from "../../src/wasm/create-server-loader.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import { DirectSocketsUdpTransport } from "../../src/wasm/transport/direct-sockets.js";
import { readWithTimeout } from "../helpers/harness.js";
import { ownerFor, within } from "../helpers/native-readable-setup.js";

test("throwing callback error hooks preserve the original diagnostic and wire close", () => {
	const original = new Error("handler failed");
	const calls: unknown[] = [];
	type Args = Parameters<typeof reportSessionCallbackError>;
	const manager = {
		onCallbackError(err: unknown) {
			calls.push(err);
			throw new Error("hook failed");
		},
		emitLog(...args: unknown[]) {
			calls.push(args);
		},
	};
	const session = {
		sessionId: 42,
		peer: { ip: "127.0.0.1", port: 4433 },
		close(info: unknown) {
			calls.push(info);
		},
	};
	reportSessionCallbackError(
		manager as unknown as Args[0],
		session as unknown as Args[1],
		"rejected",
		original,
		true,
	);
	expect(calls).toEqual([
		{ code: 0, reason: "E_INTERNAL" },
		original,
		[
			"session_callback_failed",
			{
				level: "error",
				msg: "E_INTERNAL: onSession callback rejected: handler failed",
				sessionId: "42",
				peerIp: "127.0.0.1",
				peerPort: 4433,
			},
		],
	]);
	expect(calls[1]).toBe(original);
});

test("web loader wraps initialization failures with the cause and retries only until success", async () => {
	const root = mkdtempSync(join(tmpdir(), "wt-retry-init-"));
	try {
		const source = join(import.meta.dir, "../../src");
		const loader = join(root, "src/wasm/create-server-loader.ts");
		const dist = join(root, "wasm-dist/web");
		mkdirSync(join(root, "src/wasm"), { recursive: true });
		mkdirSync(dist, { recursive: true });
		copyFileSync(join(source, "wasm/create-server-loader.ts"), loader);
		cpSync(join(source, "shared"), join(root, "src/shared"), {
			recursive: true,
		});
		writeFileSync(
			join(dist, "webtransport_wasm.js"),
			"export let count=0; export const failure=new Error('init failed'); export default async function init(){ if (++count===1) throw failure; }",
		);
		const isolated = (await import(pathToFileURL(loader).href)) as {
			loadWasmWebModule(): Promise<{ count: number; failure: Error }>;
		};
		const failure = await isolated
			.loadWasmWebModule()
			.catch((err: unknown) => err);
		if (!(failure instanceof Error))
			throw new Error("expected wrapped loader error");
		expect(failure.message).toBe(
			"prebuilt web wasm module not found: run `bun run build:wasm:dist` in a source checkout, or reinstall the published package (wasm-dist/web)",
		);
		const loaded = await isolated.loadWasmWebModule();
		expect(failure.cause).toBe(loaded.failure);
		expect(loaded.count).toBe(2);
		await isolated.loadWasmWebModule();
		expect(loaded.count).toBe(2);
	} finally {
		rmSync(root, { recursive: true, force: true });
	}
});

test("release and failed read-ahead tolerate an already settled error controller", async () => {
	const released = new Error("released");
	const ahead = new Error("read ahead");
	const events: unknown[] = [];
	const controller: ByteController = {
		desiredSize: 0,
		close() {
			throw new Error("unexpected close");
		},
		enqueue(bytes) {
			events.push([...bytes]);
		},
		error(err) {
			events.push(err);
			throw new Error("settled");
		},
	};
	const { owner } = ownerFor({ read: async () => Uint8Array.of(17) });
	settleReleased({ ...owner, releasedError: () => released }, controller);
	let reads = 0;
	owner.onRead = () => {
		if (++reads === 2) throw ahead;
	};
	type Source = { pull(c: ByteController): Promise<void> };
	let source!: Source;
	const original = globalThis.ReadableStream;
	try {
		globalThis.ReadableStream = class {
			constructor(input: Source) {
				source = input;
			}
		} as unknown as typeof ReadableStream;
		createNativeByteReadable(owner);
	} finally {
		globalThis.ReadableStream = original;
	}
	await within(source.pull(controller), "read ahead");
	expect(events).toEqual([released, [17], ahead]);
	expect(reads).toBe(2);
});

test("a throwing EOF hook balances the outstanding pull and rejects the waiting reader", async () => {
	const { owner } = ownerFor({ read: async () => null });
	const events: string[] = [];
	const failure = new Error("unexpected EOF hook failure");
	owner.onPullStart = () => events.push("start");
	owner.onPullEnd = () => events.push("end");
	owner.onEnd = () => {
		events.push("eof");
		throw failure;
	};
	const reader = createNativeByteReadable(owner).getReader();
	try {
		await expect(readWithTimeout(reader, 2000, "EOF rejection")).rejects.toBe(
			failure,
		);
		expect(events).toEqual(["start", "eof", "end"]);
	} finally {
		reader.releaseLock();
	}
});

test("a throwing native send disposal cannot replace the original stream error", async () => {
	const calls: string[] = [];
	const failure = new Error("write failed");
	const stream = new SendStream({
		handleId: 1,
		nativeHandle: {
			reset() {
				calls.push("reset");
			},
			dispose() {
				calls.push("dispose");
				throw new Error("already disposed");
			},
		},
	});
	const errors: unknown[] = [];
	stream.on("error", (err) => errors.push(err));
	const closed = new Promise<void>((resolve) => stream.once("close", resolve));
	stream.destroy(failure);
	await within(closed, "send stream close");
	expect(calls).toEqual(["reset", "dispose"]);
	expect(errors).toHaveLength(1);
	expect(errors[0]).toBe(failure);
});

const dest = { address: "127.0.0.1", port: 4433 };
test("Bun UDP reports missing support but contains packet loss and duplicate socket close", async () => {
	const prior = Bun.udpSocket;
	const calls: string[] = [];
	try {
		Bun.udpSocket = undefined as unknown as typeof Bun.udpSocket;
		await expect(
			BunUdpTransport.connect(dest.address, dest.port),
		).rejects.toThrow("Bun.udpSocket is unavailable: run under Bun");
		Bun.udpSocket = (async () => ({
			send() {
				calls.push("send");
				throw new Error("unreachable");
			},
			close() {
				calls.push("close");
				throw new Error("closed");
			},
		})) as unknown as typeof Bun.udpSocket;
		const transport = await BunUdpTransport.connect(dest.address, dest.port);
		transport.send(Uint8Array.of(1), dest);
		transport.close();
		transport.send(Uint8Array.of(2), dest);
		expect(calls).toEqual(["send", "close"]);
	} finally {
		Bun.udpSocket = prior;
	}
});

test("Direct Sockets retries a reentrant send and distinguishes failed release from closed", async () => {
	const failure = new Error("socket still locked");
	const writes: number[][] = [];
	let releases = 0;
	const drained = Promise.withResolvers<void>();
	const globals = globalThis as { UDPSocket?: unknown };
	const prior = globals.UDPSocket;
	globals.UDPSocket = class {
		closed = Promise.reject(new Error("not released"));
		opened = Promise.resolve({
			readable: {
				getReader: () => ({
					read: async () => ({ done: true }),
					releaseLock() {
						releases++;
						throw new Error("already released");
					},
				}),
			},
			writable: {
				getWriter: () => ({
					desiredSize: 1,
					async write({ data }: { data: Uint8Array }) {
						writes.push([...data]);
					},
					async abort() {},
					releaseLock() {},
				}),
			},
		});
		async close() {
			throw failure;
		}
	};
	try {
		const socket = await DirectSocketsUdpTransport.connect(
			dest.address,
			dest.port,
		);
		let notifications = 0;
		socket.onWritable(() => {
			notifications++;
			if (notifications === 2) socket.send(Uint8Array.of(32), dest);
			if (notifications === 4) drained.resolve();
		});
		socket.send(Uint8Array.of(31), dest);
		await within(drained.promise, "reentrant write drain");
		expect(writes).toEqual([[31], [32]]);
		expect(socket.pendingWriteCount).toBe(0);
		expect(socket.pendingWriteBytes).toBe(0);
		expect(socket.droppedWriteCount).toBe(0);
		const rejected = await socket.close().catch((err: unknown) => err);
		if (!(rejected instanceof Error))
			throw new Error("expected socket close rejection");
		expect(rejected).toMatchObject({
			code: "E_INTERNAL",
			message: "E_INTERNAL: Direct Sockets close failed: socket still locked",
		});
		expect(rejected.cause).toBe(failure);
		expect(releases).toBe(1);
	} finally {
		if (prior === undefined) delete globals.UDPSocket;
		else globals.UDPSocket = prior;
	}
});
