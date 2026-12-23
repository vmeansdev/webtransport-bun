import { describe, expect, test } from "bun:test";
import {
	E_BACKPRESSURE_TIMEOUT,
	E_LIMIT_EXCEEDED,
	WebTransportError,
} from "../../../src/shared/errors.js";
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

			const ingress = new Map<bigint, number[][]>();
			const server = createWasmServer(
				wasm,
				relay.endpoint(serverAddr),
				(session) => {
					serverSessions.push(session);
					const packets: number[][] = [];
					ingress.set(session.sessionId, packets);
					session.onDatagram((d) => {
						packets.push([...d]);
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

				expect(secondary.conn).toBe(primary.conn);
				expect([...ingress.keys()].sort()).toEqual(
					[primary.sessionId, secondary.sessionId].sort(),
				);
				const bytes = (text: string) => [...new TextEncoder().encode(text)];
				const messages: number[][][] = [[], []];
				const first = Promise.withResolvers<void>();
				const second = Promise.withResolvers<void>();
				const surviving = Promise.withResolvers<void>();
				primary.onDatagram((d) => {
					messages[0]?.push([...d]);
					if (messages[0]?.length === 2) surviving.resolve();
					else first.resolve();
				});
				secondary.onDatagram((d) => {
					messages[1]?.push([...d]);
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
				expect(ingress.get(primary.sessionId)).toEqual([bytes("from-primary")]);
				expect(ingress.get(secondary.sessionId)).toEqual([
					bytes("from-secondary"),
				]);
				expect(messages, "client receives exact echoes").toEqual([
					[bytes("from-primary")],
					[bytes("from-secondary")],
				]);
				const remote = serverSessions.find(
					(session) => session.sessionId === secondary.sessionId,
				);
				if (!remote) throw new Error("missing second server session");
				secondary.close();
				await withTimeout(secondary.closed, 3000, "secondary closed");
				await withTimeout(remote.closed, 3000, "server secondary closed");
				await primary.sendDatagram(new TextEncoder().encode("still-alive"));
				await withTimeout(
					surviving.promise,
					3000,
					"primary echo after secondary close",
				);
				expect(
					ingress.get(primary.sessionId),
					"server receives post-close bytes",
				).toEqual([bytes("from-primary"), bytes("still-alive")]);
				expect(ingress.get(secondary.sessionId)).toEqual([
					bytes("from-secondary"),
				]);
				expect(messages).toEqual([
					[bytes("from-primary"), bytes("still-alive")],
					[bytes("from-secondary")],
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
			try {
				await withTimeout(primary.ready, 3000, "primary ready");
				const refusal = withTimeout(
					clientMgr.openSession(primary.conn),
					3000,
					"second refused",
				);
				await expect(
					refusal,
					"session refusal preserves class",
				).rejects.toBeInstanceOf(WebTransportError);
				await expect(refusal).rejects.toMatchObject({
					code: E_LIMIT_EXCEEDED,
					message: expect.stringContaining(E_LIMIT_EXCEEDED),
				});
			} finally {
				await Promise.all([clientMgr.close(), server.close()]);
			}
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
				const secondary = await withTimeout(
					clientMgr.openSession(primary.conn),
					3000,
					"open second session",
				);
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
				const received: number[][] = [];
				const payload = Uint8Array.from({ length: 300 }, (_, i) => i);
				await clientSibling.sendDatagram(payload.slice());
				const recvDeadline = Date.now() + 3000;
				while (
					sibling.metricsSnapshot().queuedBytes !== 300 &&
					Date.now() < recvDeadline
				) {
					await Bun.sleep(5);
				}
				expect(sibling.metricsSnapshot().queuedBytes).toBe(300);
				expect(
					server.metricsSnapshot().queuedBytesGlobal,
					"global includes both owners",
				).toBe(perSession + 300);
				sibling.onDatagram((d) => received.push([...d]));
				expect(received, "sibling receives exact bytes").toEqual([
					[...payload],
				]);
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
				await Promise.all([clientMgr.close(), server.close()]);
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
				const secondary = await withTimeout(
					clientMgr.openSession(primary.conn),
					3000,
					"open second session",
				);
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
				let refusal: unknown;
				try {
					primary.createBidirectionalStream();
				} catch (e) {
					refusal = e;
				}
				expect(refusal, "bidi refusal preserves class").toBeInstanceOf(
					WebTransportError,
				);
				expect(refusal).toMatchObject({
					code: E_LIMIT_EXCEEDED,
					message: expect.stringContaining(E_LIMIT_EXCEEDED),
				});
			} finally {
				await Promise.all([clientMgr.close(), server.close()]);
			}
		},
	);
});
