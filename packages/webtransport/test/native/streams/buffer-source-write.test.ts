/**
 * Every W3C-facing write path takes a BufferSource by its underlying bytes.
 * `Buffer.from(typedArray)` copies element values truncated to a byte and
 * `Buffer.from(dataView)` is empty, so a browser-style caller writing a
 * Uint16Array/Float32Array/DataView used to send garbage while the write
 * resolved. Strings and other non-byte values must reject.
 */

import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import { Writable } from "node:stream";
import {
	createServer,
	type ServerSession,
	WebTransport,
} from "../../../src/index.js";
import { toUint8Array } from "../../../src/shared/buffer-source.js";
import { generateCertForNames } from "../../helpers/certs.js";
import {
	nextWithTimeout,
	readWithTimeout,
	withTimeout,
} from "../../helpers/harness.js";
import { connectWithRetry } from "../../helpers/network.js";

const WAIT_MS = 5000;

type Case = { label: string; make: () => unknown };

const dv = new DataView(new ArrayBuffer(3));
dv.setUint8(0, 9);
dv.setUint8(1, 8);
dv.setUint8(2, 7);
const backing = new Uint8Array([0, 0, 1, 2, 3, 4, 0]);

const CASES: Case[] = [
	{ label: "Uint16Array", make: () => new Uint16Array([0x0102, 0x0304]) },
	{ label: "Float32Array", make: () => new Float32Array([1.5]) },
	{ label: "DataView", make: () => new DataView(dv.buffer.slice(0)) },
	{ label: "ArrayBuffer", make: () => new Uint8Array([5, 6, 7]).buffer },
	{ label: "Uint8Array subarray", make: () => backing.slice().subarray(2, 6) },
	{ label: "Buffer", make: () => Buffer.from([1, 2, 3]) },
];

const expectedBytes = (v: unknown): number[] => {
	if (v instanceof ArrayBuffer) return [...new Uint8Array(v)];
	const view = v as ArrayBufferView;
	return [...new Uint8Array(view.buffer, view.byteOffset, view.byteLength)];
};

const BAD: [string, unknown][] = [
	["string", "hello"],
	["number", 42],
	["object", { length: 2 }],
];

describe("toUint8Array", () => {
	it("views typed arrays, DataViews and ArrayBuffers by their bytes", () => {
		for (const { make } of CASES) {
			const src = make();
			expect([...toUint8Array(src)]).toEqual(expectedBytes(src));
		}
		const words = new Uint16Array(Uint8Array.of(2, 1).buffer);
		expect([...toUint8Array(words)]).toEqual([2, 1]);
	});

	it("is a zero-copy view", () => {
		const src = new Uint16Array([1, 2]);
		const out = toUint8Array(src);
		expect(out.buffer).toBe(src.buffer);
		const ab = new ArrayBuffer(4);
		expect(toUint8Array(ab).buffer).toBe(ab);
	});

	it("honours byteOffset and byteLength", () => {
		const u8 = new Uint8Array([9, 1, 2, 3, 9]);
		expect([...toUint8Array(u8.subarray(1, 4))]).toEqual([1, 2, 3]);
	});

	it("accepts SharedArrayBuffer", () => {
		const sab = new SharedArrayBuffer(3);
		new Uint8Array(sab).set([4, 5, 6]);
		expect([...toUint8Array(sab)]).toEqual([4, 5, 6]);
	});

	it("reads a detached buffer as empty", () => {
		const ab = new ArrayBuffer(8);
		const view = new Uint8Array(ab);
		ab.transfer();
		expect(toUint8Array(ab).byteLength).toBe(0);
		expect(toUint8Array(view).byteLength).toBe(0);
	});

	it("rejects non-byte values with TypeError", () => {
		for (const [, v] of [...BAD, ["null", null], ["undefined", undefined]]) {
			expect(() => toUint8Array(v)).toThrow(TypeError);
		}
	});
});

describe("Node Writable keeps its own chunk semantics", () => {
	it("rejects a non-byte chunk and accepts a string", async () => {
		const seen: number[][] = [];
		const w = new Writable({
			write(chunk, _enc, cb) {
				seen.push([...chunk]);
				cb();
			},
		});
		const words = new Uint16Array(Uint8Array.of(2, 1).buffer);
		expect(() => w.write(words as never)).not.toThrow();
		expect(() => w.write(42 as never)).toThrow(TypeError);
		w.write("str");
		w.end();
		await withTimeout(
			new Promise((r) => w.on("finish", r)),
			WAIT_MS,
			"node writable finish",
		);
		expect(seen).toEqual([[2, 1], [...Buffer.from("str")]]);
	});
});

describe("BufferSource writes against a live server", () => {
	let server: ReturnType<typeof createServer>;
	let port: number;
	const sessions: ServerSession[] = [];
	const waiters: ((s: ServerSession) => void)[] = [];
	const nextSession = (): Promise<ServerSession> =>
		withTimeout(
			new Promise<ServerSession>((resolve) => {
				const queued = sessions.shift();
				if (queued) resolve(queued);
				else waiters.push(resolve);
			}),
			WAIT_MS,
			"server session",
		);
	const open = async () => {
		const w3c = new WebTransport(`https://127.0.0.1:${port}/x`, {
			tls: { insecureSkipVerify: true },
		});
		await withTimeout(w3c.ready, WAIT_MS, "client ready");
		return { w3c, session: await nextSession() };
	};

	beforeAll(() => {
		const cert = generateCertForNames(["localhost", "127.0.0.1"]);
		if (!cert) throw new Error("certificate generation failed");
		server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: (s) => {
				const w = waiters.shift();
				if (w) w(s);
				else sessions.push(s);
			},
		});
		port = server.address.port;
	});
	afterAll(async () => {
		await server.close();
	});

	const readAll = async (readable: ReadableStream<Uint8Array>) => {
		const reader = readable.getReader();
		const out: number[] = [];
		for (;;) {
			const { done, value } = await readWithTimeout(reader, WAIT_MS, "read");
			if (done || !value) return out;
			out.push(...value);
		}
	};

	for (const { label, make } of CASES) {
		it(`client stream writable sends ${label} bytes`, async () => {
			const { w3c, session } = await open();
			try {
				const src = make();
				const bidi = await w3c.createBidirectionalStream();
				const writer = bidi.writable.getWriter();
				const incoming = session.incomingBidirectionalStreams.getReader();
				await writer.write(src as Uint8Array);
				// Mutating after the write resolved must not change what arrives.
				new Uint8Array(
					src instanceof ArrayBuffer ? src : (src as ArrayBufferView).buffer,
				).fill(0xff);
				await writer.close();
				const { value } = await readWithTimeout(incoming, WAIT_MS, "incoming");
				expect(await readAll(value!.readable)).toEqual(expectedBytes(make()));
			} finally {
				w3c.close();
			}
		});

		it(`server incoming bidi writable sends ${label} bytes`, async () => {
			const { w3c, session } = await open();
			try {
				const bidi = await w3c.createBidirectionalStream();
				const cw = bidi.writable.getWriter();
				await cw.write(new Uint8Array([1]));
				const incoming = session.incomingBidirectionalStreams.getReader();
				const { value } = await readWithTimeout(incoming, WAIT_MS, "incoming");
				const sw = value!.writable.getWriter();
				const src = make();
				await sw.write(src as Uint8Array);
				new Uint8Array(
					src instanceof ArrayBuffer ? src : (src as ArrayBufferView).buffer,
				).fill(0xff);
				await sw.close();
				expect(await readAll(bidi.readable)).toEqual(expectedBytes(make()));
				await cw.close();
			} finally {
				w3c.close();
			}
		});

		it(`datagram writable sends ${label} bytes`, async () => {
			const { w3c, session } = await open();
			try {
				const iter = session.incomingDatagrams()[Symbol.asyncIterator]();
				const writer = w3c.datagrams.writable.getWriter();
				const src = make();
				await writer.write(src as Uint8Array);
				new Uint8Array(
					src instanceof ArrayBuffer ? src : (src as ArrayBufferView).buffer,
				).fill(0xff);
				const got = await nextWithTimeout(iter, WAIT_MS, "datagram");
				expect([...got.value!]).toEqual(expectedBytes(make()));
				await iter.return?.();
			} finally {
				w3c.close();
			}
		});

		it(`client sendDatagram and server sendDatagram carry ${label} bytes`, async () => {
			const accepted = nextSession();
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});
			try {
				const session = await accepted;
				const sIter = session.incomingDatagrams()[Symbol.asyncIterator]();
				const cIter = client.incomingDatagrams()[Symbol.asyncIterator]();

				const up = make();
				await client.sendDatagram(up as Uint8Array);
				new Uint8Array(
					up instanceof ArrayBuffer ? up : (up as ArrayBufferView).buffer,
				).fill(0xff);
				const gotUp = await nextWithTimeout(sIter, WAIT_MS, "server dgram");
				expect([...gotUp.value!]).toEqual(expectedBytes(make()));

				const down = make();
				await session.sendDatagram(down as Uint8Array);
				new Uint8Array(
					down instanceof ArrayBuffer ? down : (down as ArrayBufferView).buffer,
				).fill(0xff);
				const gotDown = await nextWithTimeout(cIter, WAIT_MS, "client dgram");
				expect([...gotDown.value!]).toEqual(expectedBytes(make()));
				await sIter.return?.();
				await cIter.return?.();
			} finally {
				client.close();
			}
		});
	}

	for (const [label, bad] of BAD) {
		it(`rejects a ${label} on the writables and sendDatagram`, async () => {
			const { w3c, session } = await open();
			try {
				const dg = w3c.datagrams.writable.getWriter();
				await expect(dg.write(bad as Uint8Array)).rejects.toBeInstanceOf(
					TypeError,
				);
				const bidi = await w3c.createBidirectionalStream();
				const sw = bidi.writable.getWriter();
				await expect(sw.write(bad as Uint8Array)).rejects.toBeInstanceOf(
					TypeError,
				);
				await expect(
					session.sendDatagram(bad as Uint8Array),
				).rejects.toBeInstanceOf(TypeError);
			} finally {
				w3c.close();
			}
		});
	}

	it("client sendDatagram rejects a string with TypeError", async () => {
		const accepted = nextSession();
		const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			await accepted;
			await expect(client.sendDatagram("x" as never)).rejects.toBeInstanceOf(
				TypeError,
			);
		} finally {
			client.close();
		}
	});
});
