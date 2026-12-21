/**
 * The raw `WasmStream.finish()` resolves once the peer acknowledged the FIN,
 * as native's does, for streams the client and the server opened, bidi and
 * uni; until then the stream keeps its slot. A reset after finish() rejects
 * it with E_STREAM_RESET, the end of its session or of its endpoint with
 * E_SESSION_CLOSED, and a second call returns the same promise. Until 1.0.0
 * finish() returned at once and the stream left its session before a byte of
 * the FIN was acknowledged.
 * The W3C writers and the other engine are covered by
 * test/cross-engine/close-waits-for-fin-ack-{native,wasm}-server.test.ts.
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
	trackedStreamCount,
	wasm,
} from "../../helpers/wasm-limits-setup.js";
import { wasmAvailable } from "../../helpers/wasm-availability.js";

const WAIT_MS = 3000;
const PENDING_MS = 400;

async function outcome(p: Promise<unknown>, ms = WAIT_MS) {
	return Promise.race([
		p.then(
			() => "resolved",
			(e: { code?: string }) => e.code ?? String(e),
		),
		Bun.sleep(ms).then(() => "pending"),
	]);
}

/** A managed pair over a transport that can drop every packet. */
async function droppablePair() {
	const net = droppableTransportPair();
	const options = normalizeWasmEndpointOptions({});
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
	return {
		net,
		managers: { client, server },
		sessions: {
			client: clientSession,
			server: await withTimeout(accepted, WAIT_MS, "server session"),
		},
		close: () => {
			client.close().catch(() => {});
			server.close().catch(() => {});
		},
	};
}

describe.skipIf(!wasmAvailable)(
	"raw wasm finish() waits for the FIN ack",
	() => {
		for (const side of ["client", "server"] as const)
			for (const bidi of [true, false]) {
				const name = `${side}-opened ${bidi ? "bidi" : "uni"}`;

				const setup = async () => {
					const pair = await droppablePair();
					const writer = pair.sessions[side];
					const peer = pair.sessions[side === "client" ? "server" : "client"];
					const accepted: WasmStream[] = [];
					peer.onIncomingStream((s) => {
						accepted.push(s);
					});
					const open = async () => {
						const stream = bidi
							? writer.createBidirectionalStream()
							: writer.createUnidirectionalStream();
						await stream.writeAll(Uint8Array.of(1));
						return stream;
					};
					const stream = await open();
					await waitFor(
						() => accepted.length,
						(n) => n === 1,
						WAIT_MS,
					);
					return {
						...pair,
						writer,
						stream,
						open,
						manager: pair.managers[side],
					};
				};

				test(`${name}: finish() resolves only after the peer acks, and the slot is held until then`, async () => {
					const { net, stream, manager, writer, close } = await setup();
					try {
						const active = () => writer.metricsSnapshot().streamsActive;
						expect(active()).toBe(1);
						net.setDrop(true);
						const rawFinish = manager.endpoint.streamFinish.bind(
							manager.endpoint,
						);
						const submitted: number[] = [];
						manager.endpoint.streamFinish = (id: number) => {
							submitted.push(id);
							rawFinish(id);
						};
						const finished = stream.finish();
						expect(stream.finish()).toBe(finished);
						expect(submitted, "one FIN submission per stream").toEqual([
							stream.handle,
						]);
						expect(await outcome(finished, PENDING_MS)).toBe("pending");
						expect(active()).toBe(1);
						net.setDrop(false);
						await withTimeout(finished, WAIT_MS, "peer FIN acknowledgement");
						expect(
							trackedStreamCount(manager),
							"ack preserves independent bidi receiver",
						).toBe(bidi ? 1 : 0);
					} finally {
						close();
					}
				});

				test(`${name}: a reset after finish() rejects it with E_STREAM_RESET`, async () => {
					const { net, stream, close } = await setup();
					try {
						net.setDrop(true);
						const finished = stream.finish();
						stream.reset(4);
						expect(await outcome(finished)).toBe("E_STREAM_RESET");
					} finally {
						close();
					}
				});

				test(`${name}: the session ending before the ack, or before finish(), rejects it with E_SESSION_CLOSED`, async () => {
					const { net, stream, writer, open, close } = await setup();
					try {
						const unfinished = await open();
						net.setDrop(true);
						const finished = stream.finish();
						writer.close();
						expect(await outcome(finished)).toBe("E_SESSION_CLOSED");
						expect(await outcome(unfinished.finish())).toBe("E_SESSION_CLOSED");
					} finally {
						close();
					}
				});

				test(`${name}: closing its endpoint before the ack rejects it with E_SESSION_CLOSED`, async () => {
					const { net, stream, manager, close } = await setup();
					try {
						net.setDrop(true);
						const finished = stream.finish();
						await manager.close();
						expect(await outcome(finished)).toBe("E_SESSION_CLOSED");
					} finally {
						close();
					}
				});
			}
	},
);

// A peer-opened uni stream has no send half: finish() rejects as writeAll()
// does there. It used to resolve as if a FIN had been acknowledged.
describe.skipIf(!wasmAvailable)("raw wasm finish() without a send half", () => {
	for (const side of ["client", "server"] as const)
		test(`finish() on a uni stream the ${side} accepted rejects like writeAll()`, async () => {
			const pair = await droppablePair();
			try {
				const peer = side === "client" ? "server" : "client";
				const accepted: WasmStream[] = [];
				pair.sessions[side].onIncomingStream((s) => {
					accepted.push(s);
				});
				await pair.sessions[peer]
					.createUnidirectionalStream()
					.writeAll(Uint8Array.of(1));
				await waitFor(
					() => accepted.length,
					(n) => n === 1,
					WAIT_MS,
				);
				const [incoming] = accepted as [WasmStream];
				const finished = await outcome(incoming.finish());
				const written = await outcome(incoming.writeAll(Uint8Array.of(2)));
				expect({ finished, written }).toEqual({
					finished: "E_STREAM_RESET",
					written: "E_STREAM_RESET",
				});
			} finally {
				pair.close();
			}
		});
});
