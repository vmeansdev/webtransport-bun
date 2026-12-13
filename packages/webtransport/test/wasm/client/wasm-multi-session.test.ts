import { describe, expect, test } from "bun:test";
import { E_BACKPRESSURE_TIMEOUT } from "../../../src/shared/errors.js";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
} from "../../../src/wasm/api.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

describe("wasm multi-session product surface", () => {
	test.skipIf(!wasmAvailable)(
		"two CONNECTs yield two WasmSessions with datagram isolation",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4433 };
			const clientAddr = { address: "127.0.0.1", port: 5544 };
			const serverSessions: WasmSession[] = [];

			const server = createWasmServer(
				wasm,
				relay.endpoint(serverAddr),
				(session) => {
					serverSessions.push(session);
					session.onDatagram((d) => {
						void session.sendDatagram(d);
					});
				},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{ wtMaxSessions: 2 },
			);

			const { session: primary, manager: clientMgr } = await connectWasm(
				wasm,
				relay.endpoint(clientAddr),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);
			try {
				await withTimeout(primary.ready, 3000, "primary ready");
				const secondary = await withTimeout(
					clientMgr.openSession(primary.conn),
					3000,
					"second session",
				);
				await withTimeout(secondary.ready, 3000, "secondary ready");
				expect(primary.sessionId).not.toBe(secondary.sessionId);
				expect(serverSessions.length).toBe(2);

				const messages: string[][] = [[], []];
				const first = Promise.withResolvers<void>();
				const second = Promise.withResolvers<void>();
				const surviving = Promise.withResolvers<void>();
				primary.onDatagram((d) => {
					const value = new TextDecoder().decode(d);
					messages[0]?.push(value);
					if (value === "still-alive") surviving.resolve();
					else first.resolve();
				});
				secondary.onDatagram((d) => {
					messages[1]?.push(new TextDecoder().decode(d));
					second.resolve();
				});
				await primary.sendDatagram(new TextEncoder().encode("from-primary"));
				await secondary.sendDatagram(
					new TextEncoder().encode("from-secondary"),
				);
				await withTimeout(
					Promise.all([first.promise, second.promise]),
					3000,
					"both isolated echoes",
				);
				expect(messages).toEqual([["from-primary"], ["from-secondary"]]);
				secondary.close();
				await withTimeout(secondary.closed, 3000, "secondary closed");
				await primary.sendDatagram(new TextEncoder().encode("still-alive"));
				await withTimeout(
					surviving.promise,
					3000,
					"primary echo after secondary close",
				);
				expect(messages).toEqual([
					["from-primary", "still-alive"],
					["from-secondary"],
				]);
			} finally {
				primary.close();
				await clientMgr.close();
				await server.close();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"openSession fails with E_LIMIT_EXCEEDED when peer max is 1",
		async () => {
			const relay = new InMemoryRelay();
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				() => {},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{ wtMaxSessions: 1 },
			);
			const { session: primary, manager: clientMgr } = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 5544 }),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);
			await withTimeout(primary.ready, 3000, "primary ready");
			await expect(clientMgr.openSession(primary.conn)).rejects.toThrow(
				/E_LIMIT_EXCEEDED/,
			);
			clientMgr.close();
			server.close();
		},
	);

	test.skipIf(!wasmAvailable)(
		"each session on one connection has its own maxQueuedBytesPerSession, as on native",
		async () => {
			const relay = new InMemoryRelay();
			const perSession = 2048;
			const serverSessions: WasmSession[] = [];
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				(session) => serverSessions.push(session),
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{
					wtMaxSessions: 2,
					limits: {
						maxQueuedBytesPerSession: perSession,
						maxQueuedBytesPerStream: perSession,
						maxQueuedBytesGlobal: 64 * 1024,
						backpressureTimeoutMs: 200,
					},
				},
			);
			const { session: primary, manager: clientMgr } = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 5544 }),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);
			try {
				await withTimeout(primary.ready, 3000, "primary ready");
				const secondary = await clientMgr.openSession(primary.conn);
				await withTimeout(secondary.ready, 3000, "secondary ready");
				const deadline = Date.now() + 3000;
				while (serverSessions.length < 2 && Date.now() < deadline) {
					await Bun.sleep(5);
				}
				expect(serverSessions.length).toBe(2);
				const [full, sibling] = serverSessions as [WasmSession, WasmSession];
				expect(full.conn).toBe(sibling.conn);

				// Nobody reads the first session: its unread datagrams fill its
				// own budget and no more.
				const chunk = new Uint8Array(256);
				const clientFull =
					full.sessionId === primary.sessionId ? primary : secondary;
				const clientSibling = clientFull === primary ? secondary : primary;
				for (let i = 0; i < 16; i++) await clientFull.sendDatagram(chunk);
				const fillDeadline = Date.now() + 3000;
				while (
					full.metricsSnapshot().queuedBytes < perSession &&
					Date.now() < fillDeadline
				) {
					await Bun.sleep(5);
				}
				expect(full.metricsSnapshot().queuedBytes).toBe(perSession);

				// The sibling still receives, and its charge is its own.
				const received: number[] = [];
				sibling.onDatagram((d) => received.push(d.byteLength));
				await clientSibling.sendDatagram(new Uint8Array(300));
				const recvDeadline = Date.now() + 3000;
				while (received.length === 0 && Date.now() < recvDeadline) {
					await Bun.sleep(5);
				}
				expect(received).toEqual([300]);
				expect(sibling.metricsSnapshot().queuedBytes).toBe(0);
				expect(full.metricsSnapshot().queuedBytes).toBe(perSession);

				// A server send waits on its own session's budget only.
				await sibling.sendDatagram(new Uint8Array(100));
				await expect(
					full.sendDatagram(new Uint8Array(1)),
				).rejects.toMatchObject({ code: E_BACKPRESSURE_TIMEOUT });

				// Closing the full session releases its bytes and nothing else.
				full.close();
				await withTimeout(full.closed, 2000, "session with full queue closes");
				expect(full.metricsSnapshot().queuedBytes).toBe(0);
				expect(server.metricsSnapshot().queuedBytesGlobal).toBe(0);
				await sibling.sendDatagram(new Uint8Array(100));
			} finally {
				clientMgr.close();
				server.close();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"each session on one connection has its own maxStreamsPerSessionBidi, as on native",
		async () => {
			const relay = new InMemoryRelay();
			const serverSessions: WasmSession[] = [];
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				(session) => serverSessions.push(session),
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{ wtMaxSessions: 2, limits: { maxStreamsPerSessionBidi: 1 } },
			);
			const { session: primary, manager: clientMgr } = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 5544 }),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);
			try {
				await withTimeout(primary.ready, 3000, "primary ready");
				const secondary = await clientMgr.openSession(primary.conn);
				await withTimeout(secondary.ready, 3000, "secondary ready");
				const deadline = Date.now() + 3000;
				while (serverSessions.length < 2 && Date.now() < deadline) {
					await Bun.sleep(5);
				}
				expect(serverSessions.length).toBe(2);
				const accepted = new Map<bigint, number>();
				for (const session of serverSessions) {
					session.onIncomingStream(() => {
						accepted.set(
							session.sessionId,
							(accepted.get(session.sessionId) ?? 0) + 1,
						);
					});
				}

				// One stream on each session: the second session is not held
				// back by the first session's open stream.
				const stopped: number[] = [];
				for (const session of [primary, secondary]) {
					const stream = session.createBidirectionalStream();
					stream.onStopped((code) => stopped.push(code));
					stream.write(new Uint8Array([1]));
				}
				const acceptDeadline = Date.now() + 3000;
				while (
					(accepted.get(primary.sessionId) ?? 0) +
						(accepted.get(secondary.sessionId) ?? 0) <
						2 &&
					stopped.length === 0 &&
					Date.now() < acceptDeadline
				) {
					await Bun.sleep(5);
				}
				expect(stopped).toEqual([]);
				expect(accepted.get(primary.sessionId)).toBe(1);
				expect(accepted.get(secondary.sessionId)).toBe(1);
				for (const session of serverSessions) {
					expect(session.metricsSnapshot().streamsActive).toBe(1);
				}

				// The first session's own second stream is over its cap.
				expect(() => primary.createBidirectionalStream()).toThrow(
					/E_LIMIT_EXCEEDED/,
				);
			} finally {
				clientMgr.close();
				server.close();
			}
		},
	);
});
