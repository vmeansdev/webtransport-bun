/**
 * Real-engine coverage for BufferSource writes on the WASM W3C facade.
 * wasm-bindgen copies a non-Uint8Array view into `&[u8]` element by element,
 * and a DataView has no elements, so every write entry point must reduce its
 * chunk to the underlying bytes first. Runs `createWasmServer` + `connectWasm`
 * over loopback `BunUdpTransport`.
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { ReadableStreamDefaultReader as Reader } from "node:stream/web";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
	type WasmTransportManager,
} from "../../../src/wasm/api.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import {
	toWasmServerSession,
	type WasmServerSession,
} from "../../../src/wasm/server/wasm-server-session.js";
import { WasmWebTransport } from "../../../src/wasm/facade/wasm-webtransport.js";
import {
	nextWithTimeout,
	readWithTimeout,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const WAIT_MS = 10_000;

const OPEN_RATE_LIMITS = {
	handshakesPerSec: 1000,
	handshakesBurst: 1000,
	streamOpensPerSec: 100_000,
	streamOpensBurst: 100_000,
	datagramsIngressPerSec: 1_000_000,
	datagramsIngressBurst: 1_000_000,
};

const dv = new DataView(new ArrayBuffer(3));
dv.setUint8(0, 9);
dv.setUint8(1, 8);
dv.setUint8(2, 7);
const backing = new Uint8Array([0, 0, 1, 2, 3, 4, 0]);

const CASES: { label: string; make: () => unknown }[] = [
	{ label: "Uint16Array", make: () => new Uint16Array([0x0102, 0x0304]) },
	{ label: "Float32Array", make: () => new Float32Array([1.5]) },
	{ label: "DataView", make: () => new DataView(dv.buffer.slice(0)) },
	{ label: "ArrayBuffer", make: () => new Uint8Array([5, 6, 7]).buffer },
	{ label: "Uint8Array subarray", make: () => backing.slice().subarray(2, 6) },
	{ label: "Buffer", make: () => Buffer.from([1, 2, 3]) },
];

const BAD: [string, unknown][] = [
	["string", "hello"],
	["number", 42],
	["object", { length: 2 }],
];

const expectedBytes = (v: unknown): number[] => {
	if (v instanceof ArrayBuffer) return [...new Uint8Array(v)];
	const view = v as ArrayBufferView;
	return [...new Uint8Array(view.buffer, view.byteOffset, view.byteLength)];
};

let clientManager: WasmTransportManager;
let serverManager: WasmTransportManager;
let clientSession: WasmSession;
let client: WasmWebTransport;
let server: WasmServerSession;
let clientDatagrams: Reader<Uint8Array>;
let serverDatagrams: AsyncIterator<Uint8Array>;

async function readBytes(
	reader: Reader<Uint8Array>,
	n: number,
	what: string,
): Promise<number[]> {
	const out: number[] = [];
	while (out.length < n) {
		const { done, value } = await readWithTimeout(reader, WAIT_MS, what);
		if (done) break;
		for (const b of value) out.push(b);
	}
	return out;
}

async function nextDatagram(): Promise<Uint8Array> {
	const r = await nextWithTimeout(serverDatagrams, WAIT_MS, "server dgram");
	return r.value as Uint8Array;
}

async function bidiPair() {
	const clientStream = await withTimeout(
		client.createBidirectionalStream(),
		WAIT_MS,
		"client bidi open",
	);
	// The peer only sees a stream once bytes flow.
	const w = clientStream.writable.getWriter();
	await withTimeout(w.write(new Uint8Array([0xee])), WAIT_MS, "prime");
	const incoming = server.incomingBidirectionalStreams.getReader();
	const { value } = await readWithTimeout(incoming, WAIT_MS, "incoming bidi");
	incoming.releaseLock();
	const serverStream = value as NonNullable<typeof value>;
	const serverReader = serverStream.readable.getReader();
	expect(await readBytes(serverReader, 1, "prime read")).toEqual([0xee]);
	serverReader.releaseLock();
	w.releaseLock();
	return { clientStream, serverStream };
}

beforeAll(async () => {
	if (!wasmAvailable) return;
	const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = serverUdp.localPort as number;
	let accepted: WasmSession | null = null;
	serverManager = createWasmServer(
		wasm,
		serverUdp,
		(s) => {
			accepted = s;
		},
		`127.0.0.1:${port}`,
		"127.0.0.1:0",
		{ rateLimits: OPEN_RATE_LIMITS },
	);
	const clientUdp = await BunUdpTransport.connect("127.0.0.1", port);
	const connected = await connectWasm(
		wasm,
		clientUdp,
		"localhost",
		"127.0.0.1:0",
		`127.0.0.1:${port}`,
	);
	clientSession = connected.session;
	clientManager = connected.manager;
	await withTimeout(clientSession.ready, WAIT_MS, "client ready");
	const serverSession = await waitFor(
		() => accepted,
		(s) => s !== null,
		WAIT_MS,
		5,
		"server accepted a session",
	);
	client = new WasmWebTransport(clientSession);
	server = toWasmServerSession(serverSession as unknown as WasmSession);
	clientDatagrams = client.datagrams.readable.getReader();
	serverDatagrams = server.incomingDatagrams()[Symbol.asyncIterator]();
}, 30_000);

afterAll(() => {
	clientManager?.close();
	serverManager?.close();
});

describe.skipIf(!wasmAvailable)("wasm W3C facade BufferSource writes", () => {
	for (const { label, make } of CASES) {
		test(`client stream writable sends ${label} by its bytes`, async () => {
			const { clientStream, serverStream } = await bidiPair();
			const src = make();
			const w = clientStream.writable.getWriter();
			await withTimeout(w.write(src as never), WAIT_MS, "write");
			const want = expectedBytes(src);
			const reader = serverStream.readable.getReader();
			expect(await readBytes(reader, want.length, "server read")).toEqual(want);
			reader.releaseLock();
			w.releaseLock();
		}, 30_000);

		test(`server stream writable sends ${label} by its bytes`, async () => {
			const { clientStream, serverStream } = await bidiPair();
			const src = make();
			const w = serverStream.writable.getWriter();
			await withTimeout(w.write(src as never), WAIT_MS, "write");
			const want = expectedBytes(src);
			const reader = clientStream.readable.getReader();
			expect(await readBytes(reader, want.length, "client read")).toEqual(want);
			reader.releaseLock();
			w.releaseLock();
		}, 30_000);

		test(`datagram writable sends ${label} by its bytes`, async () => {
			const src = make();
			const want = expectedBytes(src);
			const w = client.datagrams.writable.getWriter();
			await withTimeout(w.write(src as never), WAIT_MS, "dgram write");
			w.releaseLock();
			expect([...(await nextDatagram())]).toEqual(want);
		}, 30_000);

		test(`WasmServerSession.sendDatagram sends ${label} by its bytes`, async () => {
			const src = make();
			const want = expectedBytes(src);
			await withTimeout(
				server.sendDatagram(src as Uint8Array),
				WAIT_MS,
				"server sendDatagram",
			);
			const got = await readWithTimeout(
				clientDatagrams,
				WAIT_MS,
				"client dgram read",
			);
			expect([...(got.value as Uint8Array)]).toEqual(want);
		}, 30_000);

		test(`raw WasmSession.sendDatagram sends ${label} by its bytes`, async () => {
			const src = make();
			const want = expectedBytes(src);
			await withTimeout(
				clientSession.sendDatagram(src as Uint8Array),
				WAIT_MS,
				"raw sendDatagram",
			);
			expect([...(await nextDatagram())]).toEqual(want);
		}, 30_000);

		test(`raw WasmStream.writeAll sends ${label} by its bytes`, async () => {
			const { clientStream, serverStream } = await bidiPair();
			void clientStream;
			const raw = clientSession.createBidirectionalStream();
			const src = make();
			await withTimeout(
				raw.writeAll(src as Uint8Array),
				WAIT_MS,
				"raw writeAll",
			);
			const want = expectedBytes(src);
			const incoming = server.incomingBidirectionalStreams.getReader();
			const { value } = await readWithTimeout(incoming, WAIT_MS, "incoming");
			incoming.releaseLock();
			const reader = (value as NonNullable<typeof value>).readable.getReader();
			expect(await readBytes(reader, want.length, "server read")).toEqual(want);
			reader.releaseLock();
			void serverStream;
		}, 30_000);
	}

	for (const [label, bad] of BAD) {
		test(`stream and datagram writes reject a ${label} with TypeError`, async () => {
			const { clientStream } = await bidiPair();
			const w = clientStream.writable.getWriter();
			await expect(
				withTimeout(w.write(bad as never), WAIT_MS, "bad write"),
			).rejects.toBeInstanceOf(TypeError);
			// A rejected write errors its writable, so use a throwaway one.
			const dw = client.datagrams.createWritable().getWriter();
			await expect(
				withTimeout(dw.write(bad as never), WAIT_MS, "bad dgram"),
			).rejects.toBeInstanceOf(TypeError);
			await expect(server.sendDatagram(bad as never)).rejects.toBeInstanceOf(
				TypeError,
			);
		}, 30_000);
	}

	test("mutating the source after write resolves does not change what the peer receives", async () => {
		const { clientStream, serverStream } = await bidiPair();
		const src = new Uint16Array([0x0102, 0x0304]);
		const beforeStreamMutation = expectedBytes(src);
		const w = clientStream.writable.getWriter();
		await withTimeout(w.write(src as never), WAIT_MS, "write");
		src.fill(0xffff);
		const reader = serverStream.readable.getReader();
		expect(await readBytes(reader, 4, "server read")).toEqual(
			beforeStreamMutation,
		);
		reader.releaseLock();
		w.releaseLock();

		const dsrc = new Uint16Array([0x0506]);
		const beforeDatagramMutation = expectedBytes(dsrc);
		const dw = client.datagrams.writable.getWriter();
		await withTimeout(dw.write(dsrc as never), WAIT_MS, "dgram write");
		dsrc.fill(0xffff);
		dw.releaseLock();
		expect([...(await nextDatagram())]).toEqual(beforeDatagramMutation);
	}, 30_000);

	test("a 300 KiB Uint16Array needing partial writes arrives intact and in order", async () => {
		const { clientStream, serverStream } = await bidiPair();
		const src = new Uint16Array(150 * 1024);
		for (let i = 0; i < src.length; i += 1) src[i] = (i * 7919) & 0xffff;
		const want = new Uint8Array(
			src.buffer,
			src.byteOffset,
			src.byteLength,
		).slice();
		const w = clientStream.writable.getWriter();
		const writing = withTimeout(w.write(src as never), 30_000, "large write");
		const reader = serverStream.readable.getReader();
		const got = new Uint8Array(want.byteLength);
		let off = 0;
		while (off < got.byteLength) {
			const { done, value } = await readWithTimeout(
				reader,
				WAIT_MS,
				"large read",
			);
			if (done) break;
			got.set(value, off);
			off += value.byteLength;
		}
		await writing;
		expect(off).toBe(want.byteLength);
		expect(Buffer.compare(got, want)).toBe(0);
		reader.releaseLock();
		w.releaseLock();
	}, 60_000);
});
