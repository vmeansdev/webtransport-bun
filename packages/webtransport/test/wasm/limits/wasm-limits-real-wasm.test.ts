import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	normalizeWasmEndpointOptions,
	type WasmSession,
	type WasmStream,
	WasmTransportManager,
	WasmWebTransport,
} from "../../../src/wasm/api.js";
import { WasmEndpoint } from "../../../src/wasm/endpoint/endpoint.js";
import { generateCert } from "../../../src/wasm/server/wasm-cert.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";
import { wasmAvailable } from "../../helpers/wasm-availability.js";
import {
	droppableTransportPair,
	realManagedPair,
	requireValue,
	waitForSnapshot,
	wasm,
} from "../../helpers/wasm-limits-setup.js";

describe("wasm resource governor (Task 6 RED)", () => {
	test.skipIf(!wasmAvailable)(
		"real SNI rejection and certificate selection reach both the engine and manager metrics",
		async () => {
			const relay = new InMemoryRelay();
			const options = normalizeWasmEndpointOptions({});
			const address = "127.0.0.1";
			const serverAddr = `${address}:4433`;
			const fallback = generateCert(wasm, "unknown.example", 14);
			const known = generateCert(wasm, "known.example", 14);
			let accepted = 0;
			const server = WasmTransportManager.create(
				wasm,
				relay.endpoint({ address, port: 4433 }),
				true,
				serverAddr,
				"127.0.0.1:5544",
				() => {
					accepted++;
				},
				options,
			);
			const checkCounts = (
				unknownSniRejectedCount: number,
				sniCertSelections: number,
				defaultCertSelections: number,
			) => {
				const expected = {
					unknownSniRejectedCount,
					sniCertSelections,
					defaultCertSelections,
				};
				expect(JSON.parse(server.endpoint.tlsSnapshot())).toMatchObject(
					expected,
				);
				expect(server.metricsSnapshot()).toMatchObject(expected);
			};
			const handshake = async (
				serverName: string,
				port: number,
				pin: string,
			) => {
				const client = WasmTransportManager.create(
					wasm,
					relay.endpoint({ address, port }),
					false,
					`${address}:${port}`,
					serverAddr,
					null,
					options,
					pin,
				);
				try {
					await withTimeout(
						client.connectClient(serverName).ready,
						3000,
						serverName,
					);
				} finally {
					await client.close();
				}
			};
			try {
				await server.updateTls({
					certPem: fallback.certPem,
					keyPem: fallback.keyPem,
					sni: [
						{
							serverName: "known.example",
							certPem: known.certPem,
							keyPem: known.keyPem,
						},
					],
					unknownSniPolicy: "reject",
				});
				checkCounts(0, 0, 0);
				// Pin the actual fallback leaf on both unknown-name attempts. Only
				// the server's policy changes whether that leaf may be served.
				await expect(
					handshake("unknown.example", 5544, fallback.hashBase64),
				).rejects.toMatchObject({ code: "E_TLS" });
				expect(accepted).toBe(0);
				checkCounts(1, 0, 0);

				await handshake("known.example", 5545, known.hashBase64);
				expect(accepted).toBe(1);
				checkCounts(1, 1, 0);

				await server.updateTls({ unknownSniPolicy: "default" });
				await handshake("unknown.example", 5546, fallback.hashBase64);
				expect(accepted).toBe(2);
				checkCounts(1, 1, 1);
			} finally {
				await server.close();
			}
		},
		15_000,
	);

	test.skipIf(!wasmAvailable)(
		"real wasm host tokens keep bytes reserved until the host releases them",
		async () => {
			const relay = new InMemoryRelay();
			const normalized = normalizeWasmEndpointOptions({
				limits: {
					maxDatagramSize: 4,
					maxQueuedBytesGlobal: 4,
					maxQueuedBytesPerSession: 4,
					maxQueuedBytesPerStream: 4,
				},
			});
			const encoder = new TextEncoder();
			const decoder = new TextDecoder();
			let firstToken: number | undefined;
			const received: string[] = [];
			// The endpoint catches callback errors. Check each result in the test body.
			const serverReleases: boolean[] = [];
			const serverSends: boolean[] = [];
			const clientReleases: boolean[] = [];
			let sessionId = 0n;

			const server = WasmEndpoint.create(
				wasm,
				relay.a,
				true,
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				normalized,
				{
					onEstablished: (_conn, sid) => {
						sessionId = sid;
					},
					onDatagram: (conn, sid, data, token) => {
						// Release first: a send the byte budget cannot fit is
						// refused, and this one 4-byte datagram fills it.
						if (token) {
							serverReleases.push(server.releaseHostReservation(token));
						}
						serverSends.push(server.sendDatagram(conn, sid, data));
					},
				},
			);

			let established = false;
			const client = WasmEndpoint.create(
				wasm,
				relay.b,
				false,
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				normalized,
				{
					onEstablished: (_conn, sid) => {
						established = true;
						sessionId = sid;
					},
					onDatagram: (_conn, _sid, data, token) => {
						received.push(decoder.decode(data));
						if (firstToken === undefined && token) {
							firstToken = token;
							return;
						}
						if (token) {
							clientReleases.push(client.releaseHostReservation(token));
						}
					},
				},
			);

			try {
				const conn = client.connect("localhost");
				const readyDeadline = Date.now() + 3_000;
				while (!established && Date.now() < readyDeadline) {
					await Bun.sleep(5);
				}
				expect(established).toBe(true);

				expect(
					client.sendDatagram(conn, sessionId, encoder.encode("ping")),
				).toBe(true);
				const firstDeadline = Date.now() + 3_000;
				while (received.length < 1 && Date.now() < firstDeadline) {
					await Bun.sleep(5);
				}
				expect(received).toEqual(["ping"]);
				expect(serverReleases).toEqual([true]);
				expect(serverSends).toEqual([true]);
				expect(clientReleases).toEqual([]);
				expect(firstToken).toBeDefined();
				expect(JSON.parse(client.governorSnapshot())).toMatchObject({
					queuedBytesGlobal: 4,
					hostTokensActive: 1,
				});

				// The retained token fills the budget, so the endpoint refuses the
				// send itself (the host then waits or fails, as on native).
				expect(
					client.sendDatagram(conn, sessionId, encoder.encode("pong")),
				).toBe(false);
				expect(client.takeDatagramSendError()).toStartWith("E_WOULD_BLOCK");
				await Bun.sleep(100);
				expect(received).toEqual(["ping"]);
				expect(JSON.parse(client.governorSnapshot())).toMatchObject({
					queuedBytesGlobal: 4,
					hostTokensActive: 1,
				});

				const retainedToken = requireValue(firstToken, "first host token");
				expect(client.releaseHostReservation(retainedToken)).toBe(true);
				expect(client.releaseHostReservation(retainedToken)).toBe(false);
				expect(JSON.parse(client.governorSnapshot())).toMatchObject({
					queuedBytesGlobal: 0,
					hostTokensActive: 0,
				});

				expect(
					client.sendDatagram(conn, sessionId, encoder.encode("pong")),
				).toBe(true);
				const secondDeadline = Date.now() + 3_000;
				while (received.length < 2 && Date.now() < secondDeadline) {
					await Bun.sleep(5);
				}
				expect(received).toEqual(["ping", "pong"]);
				expect(serverReleases).toEqual([true, true]);
				expect(serverSends).toEqual([true, true]);
				expect(clientReleases).toEqual([true]);
				expect(JSON.parse(server.governorSnapshot())).toMatchObject({
					queuedBytesGlobal: 0,
					hostTokensActive: 0,
				});
				expect(JSON.parse(client.governorSnapshot())).toMatchObject({
					queuedBytesGlobal: 0,
					hostTokensActive: 0,
				});
			} finally {
				client.close();
				server.close();
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"real manager keeps paused datagram reservation through WHATWG pull and resumes after capacity frees",
		async () => {
			const pair = await realManagedPair({
				maxDatagramSize: 4,
				maxQueuedBytesGlobal: 4,
				maxQueuedBytesPerSession: 4,
				maxQueuedBytesPerStream: 4,
			});
			// The client cannot send while its one retained datagram fills its
			// budget (a client send fails fast, as on native), so the server
			// answers the second datagram with two: the echo and [9, 10, 11, 12].
			// Its own sends wait for the inbound reservation the callback holds,
			// one at a time: the waiting bytes of a session stay within its
			// 4-byte budget.
			pair.serverSession.onDatagram((data) => {
				const echo = pair.serverSession.sendDatagram(data);
				if (data[0] === 5) {
					void echo.then(() =>
						pair.serverSession.sendDatagram(new Uint8Array([9, 10, 11, 12])),
					);
				}
			});
			const facade = new WasmWebTransport(pair.clientSession);

			// The facade subscribes on the first read, so start one and let the
			// first datagram flow through it before checking retention.
			const datagramReader = facade.datagrams.readable.getReader();
			const primer = readWithTimeout(
				datagramReader,
				3_000,
				"wasm limits real datagram primer pull",
			);
			await Bun.sleep(20);
			pair.clientSession.sendDatagram(new Uint8Array([1, 2, 3, 4]));
			expect((await primer).value).toEqual(new Uint8Array([1, 2, 3, 4]));
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) => snapshot.hostQueuedBytesGlobal === 0,
				"primer datagram did not release its token",
			);

			void pair.clientSession.sendDatagram(new Uint8Array([5, 6, 7, 8]));
			const held = await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 4 &&
					snapshot.rustQueuedBytesGlobal === 4,
				"datagram was not retained under one logical budget",
			);
			expect(held.hostReservationsActive).toBe(1);

			await Bun.sleep(100);
			expect(pair.clientManager.resourceSnapshot().hostQueuedBytesGlobal).toBe(
				4,
			);
			expect(
				await Promise.race([
					pair.clientSession.closed.then(() => "closed"),
					Bun.sleep(100).then(() => "open"),
				]),
			).toBe("open");
			expect(pair.clientManager.resourceSnapshot().hostQueuedBytesGlobal).toBe(
				4,
			);

			const first = await readWithTimeout(
				datagramReader,
				100,
				"wasm limits real datagram retained pull",
			);
			expect(first.value).toEqual(new Uint8Array([5, 6, 7, 8]));
			const second = await readWithTimeout(
				datagramReader,
				3_000,
				"wasm limits real datagram resumed pull",
			);
			datagramReader.releaseLock();
			expect(second.value).toEqual(new Uint8Array([9, 10, 11, 12]));
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 0 &&
					snapshot.rustQueuedBytesGlobal === 0,
				"datagram pull did not release the original token",
			);

			pair.clientSession.sendDatagram(new Uint8Array([13, 14, 15, 16]));
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) => snapshot.hostQueuedBytesGlobal === 4,
				"second retained datagram",
			);
			pair.clientManager.close();
			expect(pair.clientManager.resourceSnapshot()).toMatchObject({
				hostReservationsActive: 0,
				hostQueuedBytesGlobal: 0,
				rustQueuedBytesGlobal: 0,
				rustHostTokensActive: 0,
			});
			pair.serverManager.close();
		},
		10_000,
	);

	test.skipIf(!wasmAvailable)(
		"real manager backpressures paused bidi and uni stream payloads and close-without-consume returns zero",
		async () => {
			const pair = await realManagedPair({
				maxStreamsPerSessionBidi: 1,
				maxStreamsPerSessionUni: 1,
				maxStreamsGlobal: 2,
				maxQueuedBytesGlobal: 8,
				maxQueuedBytesPerSession: 8,
				maxQueuedBytesPerStream: 4,
			});
			const facade = new WasmWebTransport(pair.clientSession);
			// Taken but never read: a peer stream flows only once taken.
			const takeBidi = readWithTimeout(
				facade.incomingBidirectionalStreams.getReader(),
				3_000,
				"take bidi",
			);
			const takeUni = readWithTimeout(
				facade.incomingUnidirectionalStreams.getReader(),
				3_000,
				"take uni",
			);
			const bidi = pair.serverSession.createBidirectionalStream();
			const uni = pair.serverSession.createUnidirectionalStream();
			await bidi.writeAll(new Uint8Array([1, 2, 3, 4]));
			await uni.writeAll(new Uint8Array([5, 6, 7, 8]));
			const taken = [await takeBidi, await takeUni];

			const held = await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 8 &&
					snapshot.hostReservationsActive === 2,
				"both stream kinds were not retained at the exact global boundary",
			);
			expect(held.rustQueuedBytesGlobal).toBe(8);
			await bidi.writeAll(new Uint8Array([9]));
			await Bun.sleep(100);
			expect(pair.clientManager.endpoint.takeLastError()).toBe("");
			expect(pair.clientManager.resourceSnapshot()).toMatchObject({
				hostReservationsActive: 2,
				hostQueuedBytesGlobal: 8,
				rustQueuedBytesGlobal: 8,
			});

			pair.clientManager.close();
			expect(pair.clientManager.resourceSnapshot()).toMatchObject({
				hostReservationsActive: 0,
				hostQueuedBytesGlobal: 0,
				rustQueuedBytesGlobal: 0,
				rustHostTokensActive: 0,
			});
			expect(taken.every((t) => !t.done)).toBe(true);
			pair.serverManager.close();
		},
		10_000,
	);

	test.skipIf(!wasmAvailable)(
		"real WHATWG stream queue retains one token until pull and recovers at the exact byte limit",
		async () => {
			const pair = await realManagedPair({
				maxQueuedBytesGlobal: 4,
				maxQueuedBytesPerSession: 4,
				maxQueuedBytesPerStream: 4,
			});
			const facade = new WasmWebTransport(pair.clientSession);
			const incomingReader = facade.incomingUnidirectionalStreams.getReader();
			const incomingRead = readWithTimeout(
				incomingReader,
				3_000,
				"wasm limits real incoming stream outer pull",
			);
			const outgoing = pair.serverSession.createUnidirectionalStream();
			const inner = requireValue(
				(await incomingRead).value,
				"real incoming stream",
			);
			incomingReader.releaseLock();

			await outgoing.writeAll(new Uint8Array([1, 2, 3, 4]));
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 4 &&
					snapshot.rustQueuedBytesGlobal === 4,
				"WHATWG stream source did not retain its token",
			);
			await outgoing.writeAll(new Uint8Array([5]));
			await Bun.sleep(25);
			expect(pair.clientManager.resourceSnapshot().hostQueuedBytesGlobal).toBe(
				4,
			);

			const reader = inner.getReader();
			const chunk = await readWithTimeout(
				reader,
				100,
				"wasm limits real incoming stream first payload pull",
			);
			expect(chunk.value).toEqual(new Uint8Array([1, 2, 3, 4]));
			const deferred = await readWithTimeout(
				reader,
				100,
				"wasm limits real incoming stream deferred payload pull",
			);
			expect(deferred.value).toEqual(new Uint8Array([5]));
			// The readable read [5] ahead into its queue once [1,2,3,4] freed
			// the budget; a chunk read ahead keeps its reservation until the
			// next pull (docs/PARITY_MATRIX.md, "Concurrent reads").
			expect(pair.clientManager.resourceSnapshot().hostQueuedBytesGlobal).toBe(
				1,
			);
			const next = readWithTimeout(
				reader,
				3_000,
				"wasm limits real incoming stream next pull",
			).catch((error: unknown) => error);
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 0 &&
					snapshot.rustQueuedBytesGlobal === 0,
				"WHATWG stream pull did not release token",
			);
			pair.clientManager.close();
			pair.serverManager.close();
			expect(await next).toMatchObject({ code: "E_SESSION_CLOSED" });
		},
		10_000,
	);

	test.skipIf(!wasmAvailable)(
		"real exact-limit retained stream payload still surfaces FIN and reset",
		async () => {
			const pair = await realManagedPair({
				maxQueuedBytesGlobal: 4,
				maxQueuedBytesPerSession: 4,
				maxQueuedBytesPerStream: 4,
			});
			const nextIncoming = () =>
				Promise.race([
					new Promise<WasmStream>((resolve) => {
						pair.clientSession.onIncomingStream(resolve);
					}),
					Bun.sleep(3_000).then(() => {
						throw new Error("incoming stream timeout");
					}),
				]);

			const finIncoming = nextIncoming();
			const finOutgoing = pair.serverSession.createUnidirectionalStream();
			const finStream = await finIncoming;
			let retainedFinPayload:
				| { readonly bytes: number; release(): boolean }
				| undefined;
			let finObserved = false;
			finStream.onData(
				(data, fin, reservation) => {
					if (data.length > 0) retainedFinPayload = reservation;
					else reservation?.release();
					if (fin) finObserved = true;
				},
				{ retainReservation: true },
			);
			await finOutgoing.writeAll(new Uint8Array([1, 2, 3, 4]));
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 4 &&
					retainedFinPayload?.bytes === 4,
				"exact-limit FIN payload was not retained",
			);
			finOutgoing.finish();
			const atFin = await waitForSnapshot(
				pair.clientManager,
				() => finObserved,
				"FIN was hidden behind the exact byte limit",
			);
			expect(atFin.hostQueuedBytesGlobal).toBe(4);
			expect(atFin.rustQueuedBytesGlobal).toBe(4);
			expect(retainedFinPayload?.release()).toBe(true);
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 0 &&
					snapshot.rustQueuedBytesGlobal === 0,
				"retained FIN payload did not release",
			);

			const resetIncoming = nextIncoming();
			const resetOutgoing = pair.serverSession.createUnidirectionalStream();
			const resetStream = await resetIncoming;
			let retainedResetPayload:
				| { readonly bytes: number; release(): boolean }
				| undefined;
			let resetCode: number | undefined;
			resetStream.onData(
				(data, _fin, reservation) => {
					if (data.length > 0) retainedResetPayload = reservation;
					else reservation?.release();
				},
				{ retainReservation: true },
			);
			resetStream.onReset((code) => {
				resetCode = code;
			});
			await resetOutgoing.writeAll(new Uint8Array([5, 6, 7, 8]));
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 4 &&
					retainedResetPayload?.bytes === 4,
				"exact-limit reset payload was not retained",
			);
			resetOutgoing.reset(37);
			const atReset = await waitForSnapshot(
				pair.clientManager,
				() => resetCode === 37,
				"reset was hidden behind the exact byte limit",
			);
			expect(atReset.hostQueuedBytesGlobal).toBe(4);
			expect(atReset.rustQueuedBytesGlobal).toBe(4);
			expect(retainedResetPayload?.release()).toBe(true);
			await waitForSnapshot(
				pair.clientManager,
				(snapshot) =>
					snapshot.hostQueuedBytesGlobal === 0 &&
					snapshot.rustQueuedBytesGlobal === 0,
				"retained reset payload did not release",
			);

			pair.clientManager.close();
			pair.serverManager.close();
		},
		15_000,
	);

	test.skipIf(!wasmAvailable)(
		"configured handshake and idle deadlines surface stable timeout diagnostics",
		async () => {
			const unreachable = new InMemoryRelay();
			const handshakeStarted = Date.now();
			await expect(
				connectWasm(
					wasm,
					unreachable.a,
					"localhost",
					"127.0.0.1:5544",
					"127.0.0.1:4433",
					{ limits: { handshakeTimeoutMs: 100, idleTimeoutMs: 1000 } },
				),
			).rejects.toMatchObject({ code: "E_HANDSHAKE_TIMEOUT" });
			expect(Date.now() - handshakeStarted).toBeLessThan(1_000);

			const transport = droppableTransportPair();
			const options = normalizeWasmEndpointOptions({
				limits: { handshakeTimeoutMs: 100, idleTimeoutMs: 1000 },
			});
			let resolveServerSession!: (session: WasmSession) => void;
			const serverSession = new Promise<WasmSession>((resolve) => {
				resolveServerSession = resolve;
			});
			const serverManager = WasmTransportManager.create(
				wasm,
				transport.a,
				true,
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				resolveServerSession,
				options,
			);
			const clientManager = WasmTransportManager.create(
				wasm,
				transport.b,
				false,
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				null,
				options,
			);
			const clientSession = clientManager.connectClient("localhost");
			await Promise.race([
				Promise.all([clientSession.ready, serverSession]),
				Bun.sleep(3_000).then(() => {
					throw new Error("timeout pair establishment failed");
				}),
			]);
			const stream = clientSession.createBidirectionalStream();
			const seen: string[] = [];
			stream.onReset((code) => seen.push(`reset:${code}`));
			stream.onSessionEnded(() => seen.push("session ended"));
			transport.setDrop(true);
			const closed = await Promise.race([
				clientSession.closed,
				Bun.sleep(3_000).then(() => {
					throw new Error("idle timeout did not fire");
				}),
			]);
			expect(closed).toEqual({ code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" });
			// 3990 closes the session; the stream ends with it, not with a reset.
			expect(seen).toEqual(["session ended"]);
			clientManager.close();
			serverManager.close();
		},
		10_000,
	);

	// metricsSnapshot() read `rateLimitedCount`, `limitExceededCount` and the
	// SNI counters from the governor snapshot, which has none of those keys,
	// so every one of them read 0 whatever the endpoint refused or served.
	test.skipIf(!wasmAvailable)(
		"metricsSnapshot carries the governor's refusal counters and the TLS counters",
		async () => {
			const relay = new InMemoryRelay();
			const server = WasmTransportManager.create(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				true,
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				() => {},
				normalizeWasmEndpointOptions({
					limits: { maxSessions: 1 },
					rateLimits: {
						handshakesPerSec: 1,
						handshakesBurst: 1,
						streamOpensPerSec: 1,
						streamOpensBurst: 1,
					},
				}),
			);
			const client = (address: string, port: number) =>
				WasmTransportManager.create(
					wasm,
					relay.endpoint({ address, port }),
					false,
					`${address}:${port}`,
					"127.0.0.1:4433",
					null,
					normalizeWasmEndpointOptions({}),
				);
			const within = <T>(promise: Promise<T>, label: string) =>
				Promise.race([
					promise,
					Bun.sleep(3_000).then(() => {
						throw new Error(`timeout: ${label}`);
					}),
				]);
			const admitted = client("127.0.0.1", 5544);
			// Same IP as `admitted`: refused by the per-IP handshake bucket.
			const sameIp = client("127.0.0.1", 5545);
			// Its own bucket, so it reaches admission and is refused at maxSessions.
			const overCap = client("127.0.0.2", 5544);
			try {
				const session = admitted.connectClient("localhost");
				await within(session.ready, "admitted session ready");

				// Burst 1: the second stream open is rate limited.
				session.createBidirectionalStream().write(Uint8Array.of(1));
				session.createBidirectionalStream().write(Uint8Array.of(2));

				const refusedByRate = sameIp.connectClient("localhost");
				const refusedByCap = overCap.connectClient("localhost");
				const rejected = await within(
					Promise.allSettled([refusedByRate.ready, refusedByCap.ready]),
					"refused clients settle",
				);
				expect(rejected).toMatchObject([
					{ status: "rejected", reason: { code: "E_RATE_LIMITED" } },
					{ status: "rejected", reason: { code: "E_LIMIT_EXCEEDED" } },
				]);

				const deadline = Date.now() + 3_000;
				let metrics = server.metricsSnapshot();
				while (
					(metrics.rateLimitedCount < 2 || metrics.limitExceededCount < 1) &&
					Date.now() < deadline
				) {
					await Bun.sleep(10);
					metrics = server.metricsSnapshot();
				}
				const governor = JSON.parse(server.endpoint.governorSnapshot()) as {
					rateLimitedHandshakeCount: number;
					rateLimitedStreamOpenCount: number;
				};
				expect(governor.rateLimitedHandshakeCount).toBe(1);
				expect(governor.rateLimitedStreamOpenCount).toBe(1);
				expect(metrics.rateLimitedCount).toBe(2);
				expect(metrics.limitExceededCount).toBe(1);

				const tls = JSON.parse(server.endpoint.tlsSnapshot()) as {
					sniCertSelections: number;
					defaultCertSelections: number;
					unknownSniRejectedCount: number;
				};
				expect(tls.defaultCertSelections).toBeGreaterThan(0);
				expect(metrics.defaultCertSelections).toBe(tls.defaultCertSelections);
				expect(metrics.sniCertSelections).toBe(tls.sniCertSelections);
				expect(metrics.unknownSniRejectedCount).toBe(
					tls.unknownSniRejectedCount,
				);
				// Distinct nonzero values catch missing and transposed fields even
				// though this real handshake used only the default certificate.
				const original = server.endpoint.tlsSnapshot;
				try {
					server.endpoint.tlsSnapshot = () =>
						JSON.stringify({
							defaultCertSelections: 2,
							sniCertSelections: 3,
							unknownSniRejectedCount: 5,
						});
					expect(server.metricsSnapshot()).toMatchObject({
						defaultCertSelections: 2,
						sniCertSelections: 3,
						unknownSniRejectedCount: 5,
					});
				} finally {
					server.endpoint.tlsSnapshot = original;
				}
			} finally {
				admitted.close();
				sameIp.close();
				overCap.close();
				server.close();
			}
		},
		15_000,
	);
});
