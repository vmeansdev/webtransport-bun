import { describe, expect, it } from "bun:test";
import {
	createServer,
	DEFAULT_LIMITS,
	DEFAULT_RATE_LIMITS,
	E_BACKPRESSURE_TIMEOUT,
	E_HANDSHAKE_TIMEOUT,
	E_INTERNAL,
	E_INVALID_ARGUMENT,
	E_LIMIT_EXCEEDED,
	E_QUEUE_FULL,
	E_RATE_LIMITED,
	E_SERVER_CLOSING,
	E_SESSION_CLOSED,
	E_SESSION_IDLE_TIMEOUT,
	E_STOP_SENDING,
	E_STREAM_RESET,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
	WT_RESET,
	WT_STOP_SENDING,
} from "../../../src/index.js";
import { generateLocalhostCert } from "../../helpers/certs.js";
import {
	forEachWithTimeout,
	nextWithTimeout,
	withTimeout,
} from "../../helpers/harness.js";
import { connectWithRetry, nextPort } from "../../helpers/network.js";

const DATAGRAM_TIMEOUT_MS = 5000;
const KEEPALIVE_DATAGRAM_TIMEOUT_MS = 15000;

describe("webtransport package exports", () => {
	it("exports createServer function", () => {
		expect(typeof createServer).toBe("function");
	});

	it("exports all stable error codes", () => {
		expect(E_TLS).toBe("E_TLS");
		expect(E_HANDSHAKE_TIMEOUT).toBe("E_HANDSHAKE_TIMEOUT");
		expect(E_SESSION_CLOSED).toBe("E_SESSION_CLOSED");
		expect(E_SERVER_CLOSING).toBe("E_SERVER_CLOSING");
		expect(E_SESSION_IDLE_TIMEOUT).toBe("E_SESSION_IDLE_TIMEOUT");
		expect(E_STREAM_RESET).toBe("E_STREAM_RESET");
		expect(E_STOP_SENDING).toBe("E_STOP_SENDING");
		expect(E_QUEUE_FULL).toBe("E_QUEUE_FULL");
		expect(E_BACKPRESSURE_TIMEOUT).toBe("E_BACKPRESSURE_TIMEOUT");
		expect(E_LIMIT_EXCEEDED).toBe("E_LIMIT_EXCEEDED");
		expect(E_RATE_LIMITED).toBe("E_RATE_LIMITED");
		expect(E_INVALID_ARGUMENT).toBe("E_INVALID_ARGUMENT");
		expect(E_UNSUPPORTED_ARGUMENT).toBe("E_UNSUPPORTED_ARGUMENT");
		expect(E_INTERNAL).toBe("E_INTERNAL");
	});

	it("exports WebTransportError class", () => {
		const err = new WebTransportError("E_TLS", "bad cert");
		expect(err).toBeInstanceOf(Error);
		expect(err.code).toBe("E_TLS");
		expect(err.message).toBe("bad cert");
		expect(err.name).toBe("WebTransportError");
	});

	it("exports stream control symbols", () => {
		expect(typeof WT_RESET).toBe("symbol");
		expect(typeof WT_STOP_SENDING).toBe("symbol");
		expect(Object.is(WT_RESET, WT_STOP_SENDING)).toBe(false);
	});

	it("exports DEFAULT_LIMITS with AGENTS.md values", () => {
		expect(Object.isFrozen(DEFAULT_LIMITS)).toBe(true);
		expect(DEFAULT_LIMITS.maxSessions).toBe(2000);
		expect(DEFAULT_LIMITS.maxStreamsPerSessionUni).toBe(200);
		expect(DEFAULT_LIMITS.maxStreamsPerSessionBidi).toBe(200);
		expect(DEFAULT_LIMITS.streamIdleWarningMs).toBe(30000);
		expect(DEFAULT_LIMITS.maxHandshakesInFlight).toBe(200);
		expect(DEFAULT_LIMITS.maxStreamsGlobal).toBe(50_000);
		expect(DEFAULT_LIMITS.maxDatagramSize).toBe(1200);
		expect(DEFAULT_LIMITS.maxQueuedBytesGlobal).toBe(512 * 1024 * 1024);
		expect(DEFAULT_LIMITS.backpressureTimeoutMs).toBe(5000);
		expect(DEFAULT_LIMITS.handshakeTimeoutMs).toBe(10_000);
		expect(DEFAULT_LIMITS.idleTimeoutMs).toBe(60_000);
	});

	it("exports DEFAULT_RATE_LIMITS", () => {
		expect(Object.isFrozen(DEFAULT_RATE_LIMITS)).toBe(true);
		expect(DEFAULT_RATE_LIMITS.handshakesPerSec).toBe(20);
		expect(DEFAULT_RATE_LIMITS.handshakesBurst).toBe(40);
		expect(DEFAULT_RATE_LIMITS.handshakesBurstPerPrefix).toBe(100);
		expect(DEFAULT_RATE_LIMITS.datagramsPerSec).toBe(2000);
	});

	it("createServer returns a server instance", async () => {
		const server = createServer({
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			expect(server).toBeDefined();
			expect(server.address).toBeDefined();
			expect(Number.isInteger(server.address.port)).toBe(true);
			expect(server.address.port).toBeGreaterThan(0);
			expect(server.address.port).toBeLessThanOrEqual(65535);
			expect(typeof server.updateCert).toBe("function");
			expect(typeof server.updateTls).toBe("function");
			expect(typeof server.replaceSniCerts).toBe("function");
			expect(typeof server.upsertSniCert).toBe("function");
			expect(typeof server.removeSniCert).toBe("function");
			expect(typeof server.setUnknownSniPolicy).toBe("function");
			expect(typeof server.tlsSnapshot).toBe("function");
			expect(typeof server.close).toBe("function");
		} finally {
			await server.close();
		}
	});

	it("createServer rejects unsupported tls.caPem with E_UNSUPPORTED_ARGUMENT", () => {
		expect(() =>
			createServer({
				port: 0,
				tls: {
					certPem: "",
					keyPem: "",
					// @ts-expect-error ServerTlsOptions has no caPem; the runtime refuses it too.
					caPem: "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----",
				},
				onSession: () => {},
			}),
		).toThrow(/E_UNSUPPORTED_ARGUMENT/);
	});

	it("createServer fails fast when startup cannot bind endpoint", async () => {
		const port = nextPort(26400, 1000);
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			expect(server.address.port).toBe(port);
			expect(() =>
				createServer({
					port,
					tls: { certPem: "", keyPem: "" },
					onSession: () => {},
				}),
			).toThrow(/E_INTERNAL: server startup failed/);
		} finally {
			await server.close();
		}
	});

	it("createServer rejects empty cert/key in production by default", () => {
		const prev = process.env.NODE_ENV;
		process.env.NODE_ENV = "production";
		try {
			expect(() =>
				createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					onSession: () => {},
				}),
			).toThrow(/E_TLS: empty certPem\/keyPem is not allowed in production/);
		} finally {
			if (prev === undefined) delete process.env.NODE_ENV;
			else process.env.NODE_ENV = prev;
		}
	});

	it("createServer allows empty cert/key in production when allowSelfSigned=true", async () => {
		const prev = process.env.NODE_ENV;
		process.env.NODE_ENV = "production";
		try {
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "", allowSelfSigned: true },
				onSession: () => {},
			});
			try {
				const client = await connectWithRetry(
					`https://127.0.0.1:${server.address.port}`,
					{ tls: { insecureSkipVerify: true } },
				);
				client.close();
			} finally {
				await server.close();
			}
		} finally {
			if (prev === undefined) delete process.env.NODE_ENV;
			else process.env.NODE_ENV = prev;
		}
	});

	it("tlsSnapshot normalizes Unicode SNI hostnames to ASCII", async () => {
		const cert = generateLocalhostCert();
		if (!cert) {
			throw new Error("failed to generate localhost certificate");
		}
		const server = createServer({
			port: nextPort(4437, 900),
			tls: {
				certPem: cert.certPem,
				keyPem: cert.keyPem,
				sni: [
					{
						serverName: "bücher.example.test",
						certPem: cert.certPem,
						keyPem: cert.keyPem,
					},
					{
						serverName: "*.münich.example.test",
						certPem: cert.certPem,
						keyPem: cert.keyPem,
					},
				],
			},
			onSession: () => {},
		});
		try {
			expect(server.tlsSnapshot()).toEqual({
				sniServerNames: [
					"*.xn--mnich-kva.example.test",
					"xn--bcher-kva.example.test",
				],
				unknownSniPolicy: "reject",
			});
		} finally {
			await server.close();
			cert.cleanup();
		}
	}, 15000);
});

describe("server congestionControl (parity backport B1)", () => {
	it("rejects invalid congestionControl as a bad argument", () => {
		expect(() =>
			createServer({
				port: nextPort(27400, 500),
				tls: { certPem: "", keyPem: "" },
				// @ts-expect-error invalid mode on purpose
				congestionControl: "warp-speed",
				onSession: () => {},
			}),
		).toThrow(/E_INVALID_ARGUMENT: congestionControl must be/);
	});

	it("defaults to cubic and exposes the effective mode", async () => {
		const server = createServer({
			port: nextPort(27400, 500),
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			expect(server.congestionControl).toBe("default");
		} finally {
			await server.close();
		}
	});

	for (const mode of ["throughput", "low-latency"] as const) {
		it(`accepts sessions and echoes traffic with congestionControl=${mode}`, async () => {
			const port = nextPort(27400, 500);
			const server = createServer({
				port,
				tls: { certPem: "", keyPem: "" },
				congestionControl: mode,
				onSession: async (s) => {
					await forEachWithTimeout(
						s.incomingDatagrams(),
						DATAGRAM_TIMEOUT_MS,
						`congestionControl=${mode} server datagram echo`,
						async (d) => {
							await s.sendDatagram(d);
						},
					).catch(() => {});
				},
			});
			expect(server.congestionControl).toBe(mode);
			const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
				tls: { insecureSkipVerify: true },
			});
			try {
				await client.sendDatagram(new Uint8Array([7, 8, 9]));
				const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
				const echoed = await nextWithTimeout(
					iter,
					DATAGRAM_TIMEOUT_MS,
					`congestionControl=${mode} client echo datagram`,
				);
				expect(echoed.done).toBe(false);
				expect(Array.from(echoed.value as Uint8Array)).toEqual([7, 8, 9]);
			} finally {
				client.close();
				await server.close();
			}
		}, 20000);
	}
});

describe("server keepalive (parity backport B2)", () => {
	it("session with limits.keepAliveIntervalMs survives past the idle timeout without traffic", async () => {
		const port = nextPort(27900, 500);
		let serverSession: any = null;
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			limits: { idleTimeoutMs: 1200, keepAliveIntervalMs: 300 },
			onSession: async (s) => {
				serverSession = s;
				// Wider than DATAGRAM_TIMEOUT_MS: this test deliberately stays quiet
				// for 3x the idle timeout before echoing anything.
				await forEachWithTimeout(
					s.incomingDatagrams(),
					KEEPALIVE_DATAGRAM_TIMEOUT_MS,
					"keepalive server datagram echo",
					async (d) => {
						await s.sendDatagram(d);
					},
				).catch(() => {});
			},
		});
		const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const deadline = Date.now() + 5000;
			while (serverSession == null && Date.now() < deadline) {
				await Bun.sleep(50);
			}
			expect(serverSession).not.toBeNull();

			let sessionClosed = false;
			serverSession.closed.then(() => {
				sessionClosed = true;
			});

			// 3x the idle timeout with zero application traffic.
			await Bun.sleep(3600);
			expect(sessionClosed).toBe(false);

			// Session must still be fully functional after the quiet period.
			await client.sendDatagram(new Uint8Array([42]));
			const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
			const echoed = await nextWithTimeout(
				iter,
				DATAGRAM_TIMEOUT_MS,
				"keepalive client echo datagram",
			);
			expect(echoed.done).toBe(false);
			expect(Array.from(echoed.value as Uint8Array)).toEqual([42]);
		} finally {
			client.close();
			await server.close();
		}
	}, 20000);

	it("control: without keepalive the same quiet session hits E_SESSION_IDLE_TIMEOUT", async () => {
		const port = nextPort(27900, 500);
		let serverSession: any = null;
		const server = createServer({
			port,
			tls: { certPem: "", keyPem: "" },
			limits: { idleTimeoutMs: 1200 },
			onSession: (s) => {
				serverSession = s;
			},
		});
		const startedAt = performance.now();
		const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const deadline = Date.now() + 5000;
			while (serverSession == null && Date.now() < deadline) {
				await Bun.sleep(50);
			}
			expect(serverSession).not.toBeNull();

			const info = await withTimeout(
				serverSession.closed,
				5000,
				"server idle close",
			);
			expect(performance.now() - startedAt).toBeGreaterThanOrEqual(1200);
			expect(info).toMatchObject({
				code: 3990,
				reason: E_SESSION_IDLE_TIMEOUT,
			});
		} finally {
			client.close();
			await server.close();
		}
	}, 20000);
});
