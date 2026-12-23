/**
 * Parity suite backend selector.
 *
 * Both backends are driven through the portable `createServer`, so the suites
 * run one server codebase against the native addon and against wasm over an
 * in-memory UDP relay.
 *
 * Default: native. Set WEBTRANSPORT_PARITY_BACKEND=wasm for the wasm path
 * (requires the wasm pkg; soft-skips when unavailable unless
 * WEBTRANSPORT_REQUIRE_WASM=1).
 */

import {
	clientPoolMetricsSnapshot,
	WebTransport,
	type WebTransportClientOptions,
} from "../../src/index.js";
import { __TESTING__ } from "../../src/internal.js";
import {
	createServer as createPortableServer,
	type PortableServer,
	type PortableServerSession,
} from "../../src/portable.js";
import type { WebTransportCloseInfo } from "../../src/shared/types.js";
import {
	connectWasm,
	normalizeWasmEndpointOptions,
	validateWasmConnectOptions,
	type WasmConnectOptions,
	type WasmSession,
	WasmTransportManager,
	WasmWebTransport,
	wasmClientPoolMetricsSnapshot,
} from "../../src/wasm/api.js";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import type { WasmWebTransportOptions } from "../../src/wasm/facade/wasm-webtransport.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { type GeneratedCert, generateLocalhostCert } from "./certs.js";
import { nativeFailure } from "./native-failure.js";
import { nextRelayPort, openWTWithRetry } from "./network.js";
import { loadWasmModule, wasmAvailable } from "./wasm-availability.js";

import { generateTestCaChain } from "./wasm-test-ca.js";

export type ParityBackend = "native" | "wasm";

export const PARITY_BACKEND: ParityBackend =
	process.env.WEBTRANSPORT_PARITY_BACKEND === "wasm" ? "wasm" : "native";

export function isWasmParityBackend(): boolean {
	return PARITY_BACKEND === "wasm";
}

export function wasmParityReady(): boolean {
	return isWasmParityBackend() && wasmAvailable;
}

/** Soft-skip when the wasm selector is requested but the pkg is missing. */
export const skipWasmParityIfUnavailable =
	isWasmParityBackend() && !wasmAvailable;

export type ParityTransport = WebTransport | WasmWebTransport;

export type ParityOpenOptions = WebTransportClientOptions &
	WasmWebTransportOptions & {
		tls?: { insecureSkipVerify?: boolean };
	};

/** The server-side session handed to suite `onSession` handlers. */
export type ParityServerSession = PortableServerSession;

type ServerLimits = {
	maxStreamsPerSessionBidi?: number;
	maxStreamsGlobal?: number;
	backpressureTimeoutMs?: number;
};

type HarnessOptions = {
	onSession?: (session: ParityServerSession) => void | Promise<void>;
	serverLimits?: ServerLimits;
};

/**
 * Client endpoint-pool counters. `hits`/`misses` mean the same on both
 * backends. Eviction accounting does not: native splits idle from broken,
 * wasm keeps one combined counter, so those fields are backend-specific.
 */
export type ParityPoolMetrics = {
	hits: number;
	misses: number;
	evictIdle?: number;
	evictBroken?: number;
	evictions?: number;
};

type ParityHarness = {
	backend: ParityBackend;
	url: string;
	open: (opts?: ParityOpenOptions) => Promise<ParityTransport>;
	/** Validate constructor options without awaiting ready (baseline/compat). */
	construct: (opts?: ParityOpenOptions) => ParityTransport;
	/** Open, await ready, then close — the pooling suites' round-trip probe. */
	openAndClose: (opts?: ParityOpenOptions) => Promise<void>;
	poolMetrics: () => ParityPoolMetrics;
	close: () => Promise<void>;
	/** Native-only server port when backend is native; 0 for wasm. */
	port: number;
	/**
	 * Drive this backend's client into a bounded handshake timeout and return
	 * the rejection. Never awaits an unbounded network wait: native uses its
	 * own 150ms deadline against a silent loopback socket, wasm dials an unbound relay address.
	 */
	handshakeTimeoutError: (opts: ParityOpenOptions) => Promise<unknown>;
	/**
	 * Send one datagram through the real client facade over a transport whose
	 * send fails with E_QUEUE_FULL. Returns the rejecting send promise.
	 */
	queueFullDatagramError: (opts: ParityOpenOptions) => Promise<void>;
};

export type { ParityHarness };

let wasmModulePromise: Promise<
	Awaited<ReturnType<typeof loadWasmModule>>
> | null = null;

async function getWasm() {
	if (!wasmAvailable) {
		throw new Error("wasm pkg unavailable for parity backend=wasm");
	}
	wasmModulePromise ??= loadWasmModule();
	return wasmModulePromise;
}

/** Start a parity harness for the selected backend. */
export async function createParityHarness(
	opts?: HarnessOptions,
): Promise<ParityHarness> {
	return isWasmParityBackend()
		? createWasmHarness(opts)
		: createNativeHarness(opts);
}

/** The portable contract requires a certificate on native too; one per process. */
let nativeCert: GeneratedCert | null = null;
function nativeTls(): { certPem: string; keyPem: string } {
	if (!nativeCert) {
		nativeCert = generateLocalhostCert();
		if (!nativeCert)
			throw new Error("failed to generate the parity certificate");
		const generated = nativeCert;
		process.once("exit", () => generated.cleanup());
	}
	return { certPem: nativeCert.certPem, keyPem: nativeCert.keyPem };
}

async function createNativeHarness(
	opts?: HarnessOptions,
): Promise<ParityHarness> {
	const server: PortableServer = await createPortableServer({
		backend: "native",
		host: "127.0.0.1",
		port: 0,
		tls: nativeTls(),
		limits: opts?.serverLimits,
		onSession: async (s) => {
			await opts?.onSession?.(s);
		},
	});
	const port = server.address.port;
	const url = `https://127.0.0.1:${port}`;
	// Warm the listener.
	const warm = await openWTWithRetry(url, {
		tls: { insecureSkipVerify: true },
	});
	warm.close();

	return {
		backend: "native",
		url,
		port,
		open: (clientOpts = {}) =>
			openWTWithRetry(url, {
				tls: { insecureSkipVerify: true },
				...clientOpts,
			}),
		construct(clientOpts = {}) {
			return new WebTransport(url, {
				tls: { insecureSkipVerify: true },
				...clientOpts,
			});
		},
		async openAndClose(clientOpts = {}) {
			const wt = await openWTWithRetry(url, {
				tls: { insecureSkipVerify: true },
				...clientOpts,
			});
			wt.close();
			await wt.closed.catch(() => {});
		},
		poolMetrics: () => clientPoolMetricsSnapshot(),
		async close() {
			await server.close();
		},
		async handshakeTimeoutError(clientOpts) {
			// A bound socket consumes packets without replying. A port refusal cannot win the race.
			const silent = await Bun.udpSocket({
				hostname: "127.0.0.1",
				port: 0,
				socket: { data() {} },
			});
			try {
				const wt = new WebTransport(`https://127.0.0.1:${silent.port}`, {
					tls: { insecureSkipVerify: true },
					limits: { handshakeTimeoutMs: 150 },
					...clientOpts,
				});
				return await wt.ready.then(
					() => {
						throw new Error("expected ready to reject");
					},
					(error: unknown) => error,
				);
			} finally {
				silent.close();
			}
		},
		async queueFullDatagramError(clientOpts) {
			// SCOPE: this exercises the JS error-remap layer only — the
			// E_QUEUE_FULL producer is a synthetic stub, not native queue
			// pressure. The real native producer is covered by error-mapping
			// suites ("client oversized datagram returns E_QUEUE_FULL"); what
			// parity asserts here is that both backends surface the same
			// error name/code for an E_QUEUE_FULL-coded failure.
			const session = __TESTING__.createNativeClientSessionForTests(
				{
					id: "strict-client",
					peerIp: "127.0.0.1",
					peerPort: 1,
					sendDatagram: async () => {
						throw nativeFailure("E_QUEUE_FULL: synthetic queue pressure");
					},
					close: () => {},
				},
				clientOpts.strictW3CErrors === true,
			);
			await session.sendDatagram(new Uint8Array([1]));
		},
	};
}

async function createWasmHarness(
	opts?: HarnessOptions,
): Promise<ParityHarness> {
	const wasm = await getWasm();
	const relay = new InMemoryRelay();
	const serverAddr = { address: "127.0.0.1", port: nextRelayPort(24400, 1000) };
	const { certPem, keyPem, caPem } = generateTestCaChain(wasm, "localhost");
	const pooledManagers = new Set<WasmTransportManager>();

	const server = await createPortableServer({
		backend: "wasm",
		host: serverAddr.address,
		port: serverAddr.port,
		tls: { certPem, keyPem },
		limits: opts?.serverLimits,
		wasmModule: wasm,
		wasmBind: async () => relay.endpoint(serverAddr),
		onSession: async (s) => {
			await opts?.onSession?.(s);
		},
	});
	const certHashBase64 = server.certHashBase64;

	// Dedicated clients pin the leaf. Pooled clients use the test CA so the
	// same trust identity remains valid when another connection reuses the endpoint.
	const connectOptions = (
		clientOpts: ParityOpenOptions,
	): WasmConnectOptions => ({
		limits: clientOpts.limits as WasmConnectOptions["limits"],
		allowPooling: clientOpts.allowPooling,
		requireUnreliable: clientOpts.requireUnreliable,
		congestionControl: clientOpts.congestionControl,
		serverCertificateHashes: clientOpts.serverCertificateHashes,
		strictW3CErrors: clientOpts.strictW3CErrors,
		datagramsReadableType: clientOpts.datagramsReadableType,
		...(clientOpts.allowPooling && !clientOpts.serverCertificateHashes
			? { caPem }
			: {}),
		...(clientOpts.allowPooling || clientOpts.serverCertificateHashes
			? {}
			: { certHashBase64 }),
	});
	const wrapOptions = (clientOpts: ParityOpenOptions) => ({
		strictW3CErrors: clientOpts.strictW3CErrors,
		datagramsReadableType: clientOpts.datagramsReadableType,
	});

	const connect = async (clientOpts: ParityOpenOptions = {}) => {
		const ephemeralClient = {
			address: "127.0.0.1",
			port: nextRelayPort(25400, 2000),
		};
		const connectOpts = connectOptions(clientOpts);
		const { session, manager } = await connectWasm(
			wasm,
			relay.endpoint(ephemeralClient),
			"localhost",
			clientOpts.allowPooling
				? "127.0.0.1:0"
				: `${ephemeralClient.address}:${ephemeralClient.port}`,
			`${serverAddr.address}:${serverAddr.port}`,
			connectOpts,
		);
		if (clientOpts.allowPooling) pooledManagers.add(manager);
		return { session, manager };
	};

	const open = async (clientOpts: ParityOpenOptions = {}) => {
		const { session, manager } = await connect(clientOpts);
		const wt = new WasmWebTransport(session, wrapOptions(clientOpts));
		const originalClose = wt.close.bind(wt);
		wt.close = (info?: WebTransportCloseInfo) => {
			originalClose(info);
			if (!clientOpts.allowPooling) void manager.close().catch(() => {});
		};
		return wt;
	};

	// Native `construct` is the synchronous URL constructor; wasm has none, and
	// connecting is async. So `construct` runs the checks connectWasm makes
	// before it dials (validateWasmConnectOptions, the same function), then
	// hands back a real WasmWebTransport over a session kept in reserve. The
	// connect-time options are validated there, not applied — `open` applies
	// them. Callers that then `close()` really do close this session; a later
	// `construct()` still works because `WasmSession.close()` is idempotent.
	const spare = await connect();

	return {
		backend: "wasm",
		url: `https://${serverAddr.address}:${serverAddr.port}`,
		port: 0,
		open,
		construct(clientOpts: ParityOpenOptions = {}) {
			validateWasmConnectOptions(connectOptions(clientOpts));
			return new WasmWebTransport(
				spare.session as WasmSession,
				wrapOptions(clientOpts),
			);
		},
		async openAndClose(clientOpts = {}) {
			const wt = await open(clientOpts);
			wt.close();
			await wt.closed.catch(() => {});
		},
		poolMetrics: () => wasmClientPoolMetricsSnapshot(),
		async close() {
			await spare.manager.close();
			await server.close();
			await Promise.all([...pooledManagers].map((manager) => manager.close()));
		},
		async handshakeTimeoutError(clientOpts) {
			// Nothing is bound at this relay address, so the relay drops every
			// packet and the connect can only end at the handshake deadline.
			const deadPort = nextRelayPort(26400, 500);
			const clientPort = nextRelayPort(26900, 500);
			return connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: clientPort }),
				"localhost",
				`127.0.0.1:${clientPort}`,
				`127.0.0.1:${deadPort}`,
				{
					certHashBase64,
					strictW3CErrors: clientOpts.strictW3CErrors,
					limits: { handshakeTimeoutMs: 150 },
				},
			).then(
				() => {
					throw new Error("expected connect to reject");
				},
				(error: unknown) => error,
			);
		},
		async queueFullDatagramError(clientOpts) {
			// Real manager and real facade over a wasm ABI whose datagram send
			// fails, mirroring the native synthetic transport.
			const manager = WasmTransportManager.create(
				queueFullWasmModule(),
				relay.endpoint({
					address: "127.0.0.1",
					port: nextRelayPort(27400, 500),
				}),
				false,
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				null,
				normalizeWasmEndpointOptions(),
			);
			const facade = new WasmWebTransport(manager.connectClient("localhost"), {
				strictW3CErrors: clientOpts.strictW3CErrors,
			});
			try {
				await facade.datagrams.writable.getWriter().write(new Uint8Array([1]));
			} finally {
				manager.close();
			}
		},
	};
}

/** A wasm ABI whose datagram send always reports a full queue. */
function queueFullWasmModule(): WasmModule {
	const base = {
		wt_new_endpoint_with_options: () => JSON.stringify({ eid: 1 }),
		wt_connect: () => 1,
		wt_send_datagram: () => false,
		wt_max_datagram_size: () => 1200,
		wt_take_last_error: () => "E_QUEUE_FULL: datagram send queue blocked",
		wt_poll_transmits: () => new Uint8Array(),
		wt_poll_event: () => undefined,
		wt_next_timeout_ms: () => -1,
		wt_governor_snapshot: () => "{}",
		wt_close_all() {},
		wt_close_endpoint() {},
	} satisfies Partial<WasmModule>;
	return new Proxy(base as unknown as WasmModule, {
		get(target, key) {
			return Reflect.get(target, key) ?? (() => 0);
		},
	});
}
