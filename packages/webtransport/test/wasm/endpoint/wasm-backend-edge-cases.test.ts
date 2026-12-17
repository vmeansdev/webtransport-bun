import { describe, expect, test } from "bun:test";
import {
	E_HANDSHAKE_TIMEOUT,
	E_RATE_LIMITED,
	E_SESSION_CLOSED,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../../../src/shared/errors.js";
import type { WebTransportLike } from "../../../src/shared/shared.js";
import {
	connectWasm,
	connectWasmUnified,
	createUnifiedClient,
	normalizeWasmEndpointOptions,
	WasmSession,
	WasmTransportManager,
	WasmWebTransport,
} from "../../../src/wasm/api.js";
import {
	WasmEndpoint,
	type WasmModule,
	type WasmSessionEvents,
} from "../../../src/wasm/endpoint/endpoint.js";
import {
	readConnPeer,
	readConnStats,
	readEndpointTlsSnapshot,
	updateEndpointTls,
} from "../../../src/wasm/endpoint/endpoint-helpers.js";
import {
	logIfLimitOrRateLimited,
	makeManagedEndpoint,
} from "../../../src/wasm/manager/manager-ops.js";
import {
	accountedReservationBytes,
	awaitClientReady,
	parseCounterSnapshot,
} from "../../../src/wasm/manager/reservations.js";
import type { UdpTransport } from "../../../src/wasm/transport/wasm-relay.js";
import { readWithTimeout } from "../../helpers/harness.js";

function makeStubUdp(overrides: Partial<UdpTransport> = {}): UdpTransport {
	return {
		send: () => {},
		onPacket: () => {},
		close: () => {},
		...overrides,
	};
}

function makeStubWasm(overrides: Partial<WasmModule> = {}): WasmModule {
	return {
		wt_new_endpoint: () => 1,
		wt_new_endpoint_with_options: () => JSON.stringify({ eid: 1 }),
		wt_new_client_with_options: () => JSON.stringify({ eid: 2 }),
		wt_connect: () => 1,
		wt_send_datagram: () => true,
		wt_max_datagram_size: () => 1200,
		wt_open_stream: () => 1,
		wt_open_session: () => 0n,
		wt_close_session: () => true,
		wt_drain_session: () => true,
		wt_conn_has_0rtt: () => false,
		wt_conn_accepted_0rtt: () => false,
		wt_enable_0rtt: () => true,
		wt_dump_client_ticket: () => new Uint8Array(0),
		wt_import_client_ticket: () => false,
		wt_stream_write: () => 0,
		wt_stream_pause: () => {},
		wt_stream_resume: () => {},
		wt_stream_finish: () => {},
		wt_stream_reset: () => {},
		wt_stream_stop: () => {},
		wt_release_host_reservation: () => true,
		wt_take_last_error: () => "",
		wt_governor_snapshot: () => "{}",
		wt_poll_transmits: () => new Uint8Array(0),
		wt_poll_event: () => undefined,
		wt_next_timeout_ms: () => -1,
		wt_handle_timeout: () => {},
		wt_handle_udp: () => {},
		wt_close_conn: () => {},
		wt_close_all: () => {},
		wt_free_endpoint: () => {},
		wt_close_endpoint: () => {},
		...overrides,
	} as unknown as WasmModule;
}

describe("wasm backend modular edge cases", () => {
	test("endpoint helpers handle closed endpoints, missing optional exports, and invalid JSON", () => {
		const minimalWasm = makeStubWasm({
			wt_conn_peer: () => "{not-json",
			wt_conn_stats: () => "{not-json",
			wt_update_tls: undefined,
			wt_tls_snapshot: undefined,
		});
		expect(readConnPeer(minimalWasm, 1, 1)).toBeNull();
		expect(readConnStats(minimalWasm, 1, 1, 0n)).toBeNull();

		const closedTls = JSON.parse(updateEndpointTls(minimalWasm, 1, true, "{}"));
		expect(closedTls.error).toBe("E_SESSION_CLOSED: endpoint is closed");
		const missingTls = JSON.parse(
			updateEndpointTls(minimalWasm, 1, false, "{}"),
		);
		expect(missingTls.error).toBe(
			"E_UNSUPPORTED_ARGUMENT: live TLS resolver unavailable on this endpoint",
		);

		const closedSnap = JSON.parse(
			readEndpointTlsSnapshot(minimalWasm, 1, true),
		);
		expect(closedSnap, "closed TLS policy").toEqual({
			unknownSniPolicy: "reject",
			defaultCertPresent: false,
			sniServerNames: [],
		});
		const missingSnap = JSON.parse(
			readEndpointTlsSnapshot(minimalWasm, 1, false),
		);
		expect(missingSnap, "legacy TLS policy").toEqual({
			unknownSniPolicy: "reject",
			defaultCertPresent: true,
			sniServerNames: [],
		});
	});

	test("WasmEndpointBase wires udp.onWritable to pump and factory surfaces wt_new_endpoint error", () => {
		let writableCb: (() => void) | undefined;
		let polls = 0;
		const wasm = makeStubWasm({
			wt_poll_transmits: () => {
				polls++;
				return new Uint8Array(0);
			},
		});
		const udp = makeStubUdp({
			onWritable: (cb) => {
				writableCb = cb;
			},
		});
		const ep = WasmEndpoint.create(
			wasm,
			udp,
			false,
			"127.0.0.1:0",
			"127.0.0.1:4433",
		);
		expect(writableCb).toBeDefined();
		const before = polls;
		(writableCb as (() => void) | undefined)?.();
		expect(polls).toBeGreaterThan(before);
		ep.close();

		const failingWasm = makeStubWasm({
			wt_new_endpoint_with_options: () => JSON.stringify({ error: "boom" }),
		});
		expect(() =>
			WasmEndpoint.create(failingWasm, udp, true, "127.0.0.1:0", "0.0.0.0:0"),
		).toThrow("E_INTERNAL: boom");
	});

	test("WasmWebTransport datagramsReadableType=bytes supports BYOB read, rejects undersized buffer, and drops post-close arrivals", async () => {
		const wasm = makeStubWasm();
		const udp = makeStubUdp();
		const mgr = WasmTransportManager.create(
			wasm,
			udp,
			false,
			"127.0.0.1:0",
			"127.0.0.1:4433",
			null,
			normalizeWasmEndpointOptions(),
		);
		const session = new WasmSession(mgr, 1, 0n, 1200);
		session._markEstablished();
		const wt = new WasmWebTransport(session, {
			datagramsReadableType: "bytes",
		});

		const reader = wt.datagrams.readable.getReader({ mode: "byob" });
		const pending = readWithTimeout(
			reader,
			2000,
			"byob-read",
			new Uint8Array(16),
		);
		let released = 0;
		session._pushDatagram(new Uint8Array([1, 2, 3, 4]), {
			bytes: 4,
			get released() {
				return released > 0;
			},
			release() {
				released++;
				return true;
			},
		});
		const first = await pending;
		expect(first.done).toBe(false);
		expect(
			Array.from(
				new Uint8Array(
					first.value?.buffer ?? new ArrayBuffer(0),
					first.value?.byteOffset ?? 0,
					first.value?.byteLength ?? 0,
				),
			),
		).toEqual([1, 2, 3, 4]);
		expect(released).toBe(1);

		const smallRead = readWithTimeout(
			reader,
			2000,
			"byob-small",
			new Uint8Array(2),
		);
		session._pushDatagram(new Uint8Array([9, 8, 7, 6]));
		await expect(smallRead).rejects.toThrow(RangeError);

		session._markClosed({ code: 0, reason: "done" });
		await wt.closed.catch(() => {});

		let postReleased = 0;
		session._pushDatagram(new Uint8Array([5]), {
			bytes: 1,
			get released() {
				return postReleased > 0;
			},
			release() {
				postReleased++;
				return true;
			},
		});
		expect(postReleased).toBe(1);
		await mgr.close();
	});

	for (const stage of ["construction", "dial"] as const) {
		test(`failed client ${stage} awaits UDP disposal and preserves the original error`, async () => {
			const failure = "E_SESSION_CLOSED: test endpoint refused dial";
			const wasm = makeStubWasm({
				wt_new_endpoint_with_options: () =>
					JSON.stringify(
						stage === "construction" ? { error: failure } : { eid: 1 },
					),
				wt_connect: () => 0,
				wt_take_last_error: () => failure,
			});
			let closed = 0;
			const udp = makeStubUdp({
				close: async () => {
					await Bun.sleep(0);
					closed++;
					throw new Error("transport cleanup failed");
				},
			});
			await expect(connectWasm(wasm, udp, "localhost")).rejects.toThrow(
				"test endpoint refused dial",
			);
			expect(closed).toBe(1);
		});
	}

	test("reservations, manager-ops, connect, and unified edge paths", async () => {
		expect(accountedReservationBytes(new Uint8Array(0), undefined, true)).toBe(
			0,
		);
		expect(parseCounterSnapshot(() => "{bad-json")).toEqual({});

		const logs: Array<{ type: string; fields?: Record<string, unknown> }> = [];
		const logger = {
			emitLog: (type: string, fields?: Record<string, unknown>) => {
				logs.push({ type, fields });
			},
		};
		logIfLimitOrRateLimited(
			logger,
			"test",
			new WebTransportError(E_RATE_LIMITED, "rate limited"),
		);
		expect(logs).toEqual([
			{
				type: "rate_limited",
				fields: { context: "test", detail: "rate limited" },
			},
		]);

		const wasm = makeStubWasm();
		const udp = makeStubUdp();
		const caEp = makeManagedEndpoint({
			wasm,
			udp,
			isServer: false,
			addr: "127.0.0.1:0",
			peerAddr: "127.0.0.1:4433",
			options: normalizeWasmEndpointOptions(),
			events: {} as WasmSessionEvents,
			caPem: "-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----",
		});
		caEp.close();

		const options = normalizeWasmEndpointOptions({
			limits: { handshakeTimeoutMs: 100 },
		});
		const mgr = WasmTransportManager.create(
			wasm,
			udp,
			false,
			"127.0.0.1:0",
			"127.0.0.1:4433",
			null,
			options,
		);
		const stalledSession = new WasmSession(mgr, 1, 0n, 1200);
		await expect(
			awaitClientReady(stalledSession, mgr, false),
		).rejects.toMatchObject({ code: E_HANDSHAKE_TIMEOUT });
		await mgr.close();

		await expect(
			connectWasm(
				wasm,
				makeStubUdp(),
				"127.0.0.1:4433",
				"127.0.0.1:0",
				"127.0.0.1:4433",
				{
					allowPooling: true,
					certHashBase64: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
				},
			),
		).rejects.toMatchObject({ code: E_UNSUPPORTED_ARGUMENT });

		let closedUdp = false;
		const badWasm = makeStubWasm({
			wt_new_endpoint_with_options: () =>
				JSON.stringify({ error: "init fail" }),
		});
		await expect(
			connectWasm(
				badWasm,
				makeStubUdp({
					close: () => {
						closedUdp = true;
					},
				}),
				"127.0.0.1:4433",
				"127.0.0.1:0",
				"127.0.0.1:4433",
			),
		).rejects.toThrow("init fail");
		expect(closedUdp).toBe(true);

		const stallWasm = makeStubWasm({ wt_connect: () => 1 });
		await expect(
			connectWasmUnified(
				stallWasm,
				makeStubUdp(),
				"127.0.0.1:4433",
				"127.0.0.1:0",
				"127.0.0.1:4433",
				{ limits: { handshakeTimeoutMs: 100 } },
			),
		).rejects.toMatchObject({ code: E_HANDSHAKE_TIMEOUT });

		const sentinel = {
			ready: Promise.resolve(),
		} as unknown as WebTransportLike;
		const nativeResult = await createUnifiedClient({
			kind: "native",
			create: () => sentinel,
		});
		expect(nativeResult).toBe(sentinel);

		let puts = 0;
		const rejectStoreWasm = makeStubWasm({
			wt_connect: () => 1,
			wt_dump_client_ticket: () => new Uint8Array([1, 2, 3]),
		});
		await expect(
			connectWasm(
				rejectStoreWasm,
				makeStubUdp(),
				"127.0.0.1:4433",
				"127.0.0.1:0",
				"127.0.0.1:4433",
				{
					enable0Rtt: true,
					limits: { handshakeTimeoutMs: 100 },
					ticketStore: {
						get: async () => null,
						take: async () => null,
						put: async () => {
							puts++;
							throw new Error("disk full");
						},
					},
				},
			),
		).rejects.toMatchObject({ code: E_HANDSHAKE_TIMEOUT });

		expect(puts).toBe(1);
		for (const closeThrows of [false, true]) {
			let closeAttempts = 0;
			let readyToEmit = false;
			let emittedEstablished = false;
			let udpClosedOnWrapError = false;
			const establishWasm = makeStubWasm({
				wt_connect: () => 1,
				wt_next_timeout_ms: () => (emittedEstablished ? -1 : 5),
				wt_handle_timeout: () => {
					readyToEmit = true;
				},
				wt_poll_event: () => {
					if (!readyToEmit || emittedEstablished) return undefined;
					emittedEstablished = true;
					return new Uint8Array([2, 1, 0]);
				},
				wt_dump_client_ticket: () => new Uint8Array([1, 2, 3]),
			});
			const origOnDatagram = WasmSession.prototype.onDatagram;
			WasmSession.prototype.onDatagram = function (this: WasmSession) {
				const close = this.close.bind(this);
				this.close = () => {
					closeAttempts++;
					if (closeThrows) throw new Error("secondary close failure");
					close();
				};
				throw new Error("facade wrap failed");
			};
			try {
				await expect(
					connectWasmUnified(
						establishWasm,
						makeStubUdp({
							close: () => {
								udpClosedOnWrapError = true;
							},
						}),
						"127.0.0.1:4433",
						"127.0.0.1:0",
						"127.0.0.1:4433",
						{
							enable0Rtt: true,
							ticketStore: {
								get: async () => null,
								take: async () => null,
								put: async () => {
									throw new Error("persist fail");
								},
							},
						},
					),
				).rejects.toThrow("facade wrap failed");
				expect(closeAttempts).toBe(1);
				expect(udpClosedOnWrapError).toBe(true);
			} finally {
				WasmSession.prototype.onDatagram = origOnDatagram;
			}
		}
	});
});

test("endpoint callback failures reach the owner and facade sends preserve raw error detail", async () => {
	const manager = WasmTransportManager.create(
		makeStubWasm(),
		makeStubUdp(),
		false,
		"127.0.0.1:0",
		"127.0.0.1:4433",
		null,
		normalizeWasmEndpointOptions(),
	);
	try {
		const errors: unknown[] = [];
		manager.onCallbackError = (error) => errors.push(error);
		const failure = new Error("event listener failed");
		manager.endpoint.onError?.(failure);
		expect(errors).toHaveLength(1);
		expect(errors[0], "original event failure").toBe(failure);
		for (const cause of [new Error("socket ended"), "socket ended"]) {
			const session = new WasmSession(manager, 1, 0n, 1200);
			session._markEstablished();
			const wt = new WasmWebTransport(session);
			session.sendDatagram = async () => {
				throw cause;
			};
			await expect(
				wt.datagrams.writable.getWriter().write(Uint8Array.of(1)),
			).rejects.toMatchObject({
				code: E_SESSION_CLOSED,
				message: "socket ended",
			});
			session._markClosed({ code: 0, reason: "done" });
			await wt.closed;
		}
	} finally {
		await manager.close();
	}
});

test("the facade returns the oldest reservation on overflow and the last on byte-reader cancel", async () => {
	const { createDatagramReadable } = await import(
		"../../../src/wasm/facade/wt-datagrams.js"
	);
	type Reservation =
		import("../../../src/wasm/manager/reservations.js").WasmPayloadReservation;
	let push!: (data: Uint8Array, reservation: Reservation) => void;
	const released: number[] = [];
	const session = {
		maxQueuedBytesPerSession: 2,
		onDatagram(cb: typeof push) {
			push = cb;
		},
	} as unknown as WasmSession;
	const { readable } = createDatagramReadable(session, "bytes");
	const send = (n: number) =>
		push(Uint8Array.of(n), {
			bytes: 1,
			get released() {
				return released.includes(n);
			},
			release() {
				released.push(n);
				return true;
			},
		});
	send(1);
	send(2);
	send(3);
	expect(released).toEqual([1]);
	const reader = readable.getReader();
	const result = await readWithTimeout(reader, 1000, "first retained datagram");
	expect(result.value).toEqual(Uint8Array.of(2));
	expect(released).toEqual([1, 2]);
	await reader.cancel();
	expect(released).toEqual([1, 2, 3]);
});

test("the /wasm JavaScript helpers preserve unknown codes without inventing a browser name", async () => {
	const { normalizeW3CBrowserName, createW3CMappedError } = await import(
		"../../../src/wasm.js"
	);
	// @ts-expect-error A JavaScript caller can supply a code outside ErrorCode.
	expect(normalizeW3CBrowserName("E_FUTURE")).toBeUndefined();
	// @ts-expect-error Exercise the same unknown code through strict error creation.
	expect(createW3CMappedError("E_FUTURE", "new failure", true)).toMatchObject({
		code: "E_FUTURE",
		name: "WebTransportError",
		message: "new failure",
	});
});
