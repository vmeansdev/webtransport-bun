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
	type WasmStream,
	WasmTransportManager,
} from "../../../src/wasm/api.js";
import { waitFor, withTimeout } from "../../helpers/harness.js";
import {
	droppableTransportPair,
	wasm,
} from "../../helpers/wasm-limits-setup.js";
import { wasmAvailable } from "../../helpers/wasm-availability.js";

const WAIT_MS = 6000;
const BIG = 4 * 1024 * 1024;

async function outcome(p: Promise<unknown>, ms = WAIT_MS) {
	return Promise.race([
		p.then(
			() => "resolved",
			(e: { code?: string }) => e.code ?? String(e),
		),
		Bun.sleep(ms).then(() => "pending"),
	]);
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
	await stream.writeAll(Uint8Array.of(1));
	await waitFor(
		() => incoming.length,
		(n) => n === 1,
		WAIT_MS,
	);
	const [peerStream] = incoming as [WasmStream];
	const peer = { got: 0, fin: false, reset: null as number | null };
	peerStream.onData((d: Uint8Array, fin: boolean) => {
		peer.got += d.length;
		peer.fin ||= fin;
	});
	peerStream.onReset((code: number) => {
		peer.reset = code;
	});
	return {
		net,
		stream,
		peer,
		close: () => {
			client.close().catch(() => {});
			server.close().catch(() => {});
		},
	};
}

describe.skipIf(!wasmAvailable)(
	"raw wasm finish() over a blocked writeAll()",
	() => {
		test("the FIN follows the write's last byte", async () => {
			const { net, stream, peer, close } = await pairWith(5000);
			try {
				net.setDrop(true);
				const written = stream.writeAll(new Uint8Array(BIG));
				await Bun.sleep(100);
				const finished = stream.finish();
				net.setDrop(false);
				expect(await outcome(written)).toBe("resolved");
				expect(await outcome(finished)).toBe("resolved");
				await waitFor(
					() => peer.fin,
					(fin) => fin,
					WAIT_MS,
				);
				expect(peer).toEqual({ got: BIG + 1, fin: true, reset: null });
			} finally {
				close();
			}
		}, 20_000);

		test("a write that fails rejects finish() with its error and the peer sees a reset", async () => {
			const { net, stream, peer, close } = await pairWith(300);
			try {
				net.setDrop(true);
				const written = stream.writeAll(new Uint8Array(BIG));
				await Bun.sleep(100);
				const finished = stream.finish();
				const ends = [await outcome(written), await outcome(finished)];
				expect(ends).toEqual([
					"E_BACKPRESSURE_TIMEOUT",
					"E_BACKPRESSURE_TIMEOUT",
				]);
				net.setDrop(false);
				await waitFor(
					() => peer.reset,
					(code) => code !== null,
					WAIT_MS,
				);
				expect(peer.fin).toBe(false);
			} finally {
				close();
			}
		}, 20_000);
	},
);
