/**
 * The raw `WasmStream.finish()` called while a `writeAll()` on the same
 * stream is still blocked on flow control waits for that write: the FIN goes
 * after its last byte, and if the write fails finish() rejects with the same
 * error and the peer sees a reset, not a FIN. Until 1.0.0 the FIN went out at
 * once, the write failed at the FIN's offset and finish() resolved as
 * acknowledged, so the peer read a clean end of stream on truncated data.
 */

import { describe, expect, test } from "bun:test";
import {
	normalizeWasmEndpointOptions,
	type WasmSession,
	WasmStream,
	WasmTransportManager,
} from "../../../src/wasm/api.js";
import { SendHalf } from "../../../src/wasm/session/stream-send-half.js";
import { waitFor, withTimeout } from "../../helpers/harness.js";
import { wasmAvailable } from "../../helpers/wasm-availability.js";
import {
	droppableTransportPair,
	wasm,
} from "../../helpers/wasm-limits-setup.js";

const WAIT_MS = 6000;
const BIG = 4 * 1024 * 1024;
function payload() {
	const bytes = new Uint8Array(BIG);
	for (let i = 0; i < bytes.length; i++) bytes[i] = i % 251;
	return bytes;
}

async function pairWith(backpressureTimeoutMs: number) {
	const net = droppableTransportPair();
	const options = normalizeWasmEndpointOptions({
		limits: { backpressureTimeoutMs },
	});
	let accept!: (session: WasmSession) => void;
	const accepted = new Promise<WasmSession>((resolve) => {
		accept = resolve;
	});
	const server = WasmTransportManager.create(
		wasm,
		net.a,
		true,
		"127.0.0.1:4433",
		"127.0.0.1:5544",
		accept,
		options,
	);
	const client = WasmTransportManager.create(
		wasm,
		net.b,
		false,
		"127.0.0.1:5544",
		"127.0.0.1:4433",
		null,
		options,
	);
	const clientSession = client.connectClient("localhost");
	await withTimeout(clientSession.ready, WAIT_MS, "client ready");
	const serverSession = await withTimeout(accepted, WAIT_MS, "server session");
	const incoming: WasmStream[] = [];
	serverSession.onIncomingStream((s) => {
		incoming.push(s);
	});
	const stream = clientSession.createUnidirectionalStream();
	await withTimeout(stream.writeAll(Uint8Array.of(1)), WAIT_MS, "opening byte");
	await waitFor(
		() => incoming.length,
		(n) => n === 1,
		WAIT_MS,
	);
	const [peerStream] = incoming as [WasmStream];
	const peer = {
		got: 0,
		fin: false,
		reset: null as number | null,
		finOffsets: [] as number[],
		corruptAt: null as number | null,
	};
	peerStream.onData((d: Uint8Array, fin: boolean) => {
		for (let j = 0; j < d.length; j++) {
			const offset = peer.got + j;
			if (d[j] !== (offset === 0 ? 1 : (offset - 1) % 251)) {
				peer.corruptAt ??= offset;
				break;
			}
		}
		peer.got += d.length;
		if (fin) peer.finOffsets.push(peer.got);
		peer.fin ||= fin;
	});
	peerStream.onReset((code: number) => {
		peer.reset = code;
	});
	// Inspect the actual pressure transition before yielding. This keeps FIN
	// concurrent with the blocked write even on a delayed test runner.
	const beginBlockedWrite = () => {
		const before = clientSession.metricsSnapshot().streamWriteWaitCount;
		const written = stream.writeAll(payload());
		written.catch(() => {});
		expect(
			clientSession.metricsSnapshot().streamWriteWaitCount,
			"write reached backpressure before FIN",
		).toBe(before + 1);
		return written;
	};
	return {
		beginBlockedWrite,
		net,
		stream,
		peer,
		close: () =>
			withTimeout(
				Promise.all([client.close(), server.close()]),
				WAIT_MS,
				"manager cleanup",
			),
	};
}

describe.skipIf(!wasmAvailable)(
	"raw wasm finish() over a blocked writeAll()",
	() => {
		test("the FIN follows the write's last byte", async () => {
			const { net, stream, peer, close, beginBlockedWrite } =
				await pairWith(5000);
			try {
				net.setDrop(true);
				const written = beginBlockedWrite();
				const finished = stream.finish();
				net.setDrop(false);
				await withTimeout(written, WAIT_MS, "blocked write recovery");
				await withTimeout(finished, WAIT_MS, "FIN after recovered write");
				await waitFor(
					() => peer.fin,
					(fin) => fin,
					WAIT_MS,
				);
				expect(peer.corruptAt, "all received bytes match").toBeNull();
				expect(peer).toEqual({
					got: BIG + 1,
					fin: true,
					reset: null,
					finOffsets: [BIG + 1],
					corruptAt: null,
				});
			} finally {
				await close();
			}
		}, 20_000);

		test("a write that fails rejects finish() with its error and the peer sees a reset", async () => {
			const { net, stream, peer, close, beginBlockedWrite } =
				await pairWith(300);
			try {
				net.setDrop(true);
				const written = beginBlockedWrite();
				const finished = stream.finish();
				const [writeResult, finishResult] = await withTimeout(
					Promise.allSettled([written, finished]),
					WAIT_MS,
					"write and FIN rejection",
				);
				expect(writeResult).toMatchObject({
					status: "rejected",
					reason: { code: "E_BACKPRESSURE_TIMEOUT" },
				});
				expect(finishResult).toMatchObject({
					status: "rejected",
					reason: { code: "E_BACKPRESSURE_TIMEOUT" },
				});
				if (
					writeResult.status !== "rejected" ||
					finishResult.status !== "rejected"
				)
					throw new Error("expected both operations to reject");
				expect(finishResult.reason, "same write failure").toBe(
					writeResult.reason,
				);
				net.setDrop(false);
				await waitFor(
					() => peer.reset,
					(code) => code !== null,
					WAIT_MS,
				);
				expect(peer.reset).toBe(0);
				expect(peer.fin).toBe(false);
			} finally {
				await close();
			}
		}, 20_000);
	},
);

test("an immediate FIN submission fault rejects the original finish promise exactly once", async () => {
	const cause = new Error("fixture FIN fault");
	const calls: number[] = [];
	const manager = {
		endpoint: {
			streamFinish(handle: number) {
				calls.push(handle);
				throw cause;
			},
		},
	} as unknown as WasmTransportManager;
	const stream = new WasmStream(manager, 1, 7, true);
	const first = stream.finish();
	expect(stream.finish()).toBe(first);
	await expect(withTimeout(first, 500, "immediate FIN failure")).rejects.toBe(
		cause,
	);
	expect(calls).toEqual([7]);
});

test("a held FIN failure preserves preceding write success and rejects later writes before submission", async () => {
	const half = new SendHalf(false);
	let unblock!: () => void;
	const gate = new Promise<void>((resolve) => {
		unblock = resolve;
	});
	const events: string[] = [];
	const reset = () => {
		events.push("reset");
	};
	const writing = half.write(
		() => false,
		async () => {
			await gate;
			events.push("written");
		},
		reset,
	);
	const cause = new Error("deferred FIN fault");
	const fin = half.finish(false, () => {
		events.push("fin");
		throw cause;
	});
	try {
		await expect(
			withTimeout(
				half.write(
					() => false,
					async () => {
						events.push("late");
					},
					reset,
				),
				500,
				"late write",
			),
		).rejects.toMatchObject({ code: "E_STREAM_RESET" });
		expect(events).toEqual([]);
	} finally {
		unblock();
	}
	await withTimeout(writing, 500, "preceding write");
	await expect(withTimeout(fin, 500, "held FIN")).rejects.toBe(cause);
	expect(half.finish(false, () => events.push("retry"))).toBe(fin);
	expect(events).toEqual(["written", "fin"]);
	expect(half.done).toBe(false);
	half.sessionEnded();
	expect(half.done).toBe(true);
});

test("acknowledged send half requires no further FIN", async () => {
	const half = new SendHalf(false);
	half.acked();
	let attempts = 0;
	await withTimeout(
		half.finish(false, () => attempts++),
		500,
		"prior ACK",
	);
	expect(attempts).toBe(0);
});
