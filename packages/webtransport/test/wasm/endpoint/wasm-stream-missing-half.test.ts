import { describe, expect, test } from "bun:test";
import { WebTransportError } from "../../../src/shared/errors.js";
import { connectWasm, createWasmServer } from "../../../src/wasm/api.js";
import type { WasmStream } from "../../../src/wasm/session/stream.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

async function waitFor(check: () => boolean, ms = 3000): Promise<void> {
	const deadline = performance.now() + ms;
	while (!check() && performance.now() < deadline) await Bun.sleep(5);
	expect(check()).toBe(true);
}

// A uni stream has only the half of the side that opened it. Calling the op
// for the other half used to reach a quinn-proto assertion, trap the wasm
// module, and fail every later call with "endpoint registry unavailable".
describe("wasm raw stream ops on a half the stream does not have", () => {
	test.skipIf(!wasmAvailable)(
		"stop() on an outgoing uni and finish()/reset()/write() on an incoming uni leave both endpoints usable",
		async () => {
			const relay = new InMemoryRelay();
			const incoming: WasmStream[] = [];
			const echoed: string[] = [];
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				(session) => {
					session.onIncomingStream((s) => {
						incoming.push(s);
						if (s.bidi) s.onData((data) => void s.write(data));
					});
				},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{},
			);
			const { session, manager } = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 5544 }),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);
			try {
				await withTimeout(session.ready, 3000, "missing half ready");
				const uni = session.createUnidirectionalStream();
				expect(uni.write(Uint8Array.of(1))).toBe(1);
				uni.stop(0);
				expect(uni.write(Uint8Array.of(2))).toBe(1);
				await waitFor(() => incoming.length === 1);
				const peerUni = incoming[0] as WasmStream;
				const received: number[] = [];
				let ended = false;
				peerUni.onData((data, fin) => {
					received.push(...data);
					if (fin) ended = true;
				});
				await expect(
					withTimeout(
						peerUni.writeAll(Uint8Array.of(9)),
						3000,
						"receive-only writeAll",
					),
					"receive-only writeAll has no peer code",
				).rejects.toMatchObject({
					code: "E_STREAM_RESET",
					source: "stream",
					streamErrorCode: null,
				});
				const finish = withTimeout(
					peerUni.finish(),
					3000,
					"receive-only finish",
				);
				await expect(
					finish,
					"receive-only finish rejects",
				).rejects.toBeInstanceOf(WebTransportError);
				await expect(
					finish,
					"receive-only finish has no peer code",
				).rejects.toMatchObject({
					code: "E_STREAM_RESET",
					source: "stream",
					streamErrorCode: null,
				});
				peerUni.reset(3);
				expect(peerUni.write(Uint8Array.of(9))).toBe(-1);
				expect(
					server.endpoint.takeStreamWriteError(),
					"missing send half diagnostic",
				).toBe("E_INVALID_ARGUMENT: stream has no send half");
				expect(
					server.endpoint.takeStreamWriteError(),
					"write diagnostic consumed once",
				).toBe("");
				expect(uni.write(Uint8Array.of(3))).toBe(1);
				await withTimeout(uni.finish(), 3000, "valid send half FIN");
				await waitFor(() => ended);
				expect(received, "valid uni half delivers through FIN").toEqual([
					1, 2, 3,
				]);

				const bidi = session.createBidirectionalStream();
				bidi.onData((data) => echoed.push(new TextDecoder().decode(data)));
				expect(bidi.write(new TextEncoder().encode("alive"))).toBe(5);
				await waitFor(() => echoed.join("") === "alive");
			} finally {
				await withTimeout(
					Promise.all([manager.close(), server.close()]),
					3000,
					"missing half cleanup",
				);
			}
		},
	);
});
