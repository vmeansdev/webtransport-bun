// Plug-and-play wasm server for Chromium Isolated Web Apps + Direct Sockets.
// Distinct from the root native `createServer` (sync, napi addon).

import {
	assertCertGenerationOptions,
	serveOverUdp,
	WASM_ENDPOINT_OPTION_KEYS,
	type WasmEndpointOptions,
	type WasmSession,
	type WasmTransportManager,
} from "./backend.js";
import type { WasmModule } from "./backend-wasm.js";
import { normalizeBindHost } from "./bind-host.js";
import { DirectSocketsUdpTransport } from "./direct-sockets.js";
import {
	E_INVALID_ARGUMENT,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	type ErrorCode,
	WebTransportError,
} from "./errors.js";
import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownEntryKeys,
	assertKnownKeys,
	optionKeys,
} from "./options.js";
import {
	assertCertPairArgument,
	assertNoServerCaPem,
	assertNoServerName,
	assertPemArgument,
	assertServerNameArgument,
	assertSniEntriesArgument,
	assertSniEntryArgument,
	assertTlsArgumentObject,
	assertTlsUpdateArgument,
	validateUnknownSniPolicy,
} from "./server-tls-args.js";
import type { UdpTransport } from "./wasm-relay.js";
import {
	toWasmServerSession,
	type WasmServerSession,
} from "./wasm-server-session.js";

/** One SNI mapping: a server name and the PEM pair to serve for it. */
export type WasmSniEntry = {
	serverName: string;
	certPem: string | Uint8Array;
	keyPem: string | Uint8Array;
};

export type WasmCreateServerTls = {
	/** PEM certificate. Required unless `allowSelfSigned` is true. */
	certPem?: string | Uint8Array;
	/** PEM private key. Required unless `allowSelfSigned` is true. */
	keyPem?: string | Uint8Array;
	/** When true, empty PEM is allowed and a fresh P-256 cert is generated. */
	allowSelfSigned?: boolean;
	/** Common name for generated certs (default "localhost"); a non-empty string. */
	commonName?: string;
	/** Validity days for generated certs: an integer in 1..14 (default 14). */
	validityDays?: number;
	/** SNI entries; names are normalized as on the native server (see `updateTls`). */
	sni?: WasmSniEntry[];
	unknownSniPolicy?: "reject" | "default";
};

export type WasmCreateServerOptions = {
	/**
	 * Bind host: an IPv4 or IPv6 literal (brackets optional), as on native.
	 * Default "127.0.0.1" (IWA loopback-friendly).
	 */
	host?: string;
	/**
	 * UDP port. Pass 0 for an OS-assigned ephemeral port; the real port is on
	 * the returned server's `address.port`.
	 */
	port: number;
	tls: WasmCreateServerTls;
	/** Called for each accepted session (wasm session facade, not native ServerSession). */
	onSession: (session: WasmServerSession) => void | Promise<void>;
	log?: (event: { type: string; [key: string]: unknown }) => void;
	debug?: boolean;
	/** Pre-initialized wasm module. When omitted, loads `wasm-dist/web`. */
	wasm?: WasmModule;
	/**
	 * Injectable UDP bind (tests). Default: DirectSocketsUdpTransport.bind.
	 * When omitted and UDPSocket is unavailable, fails closed.
	 */
	bind?: (localAddress: string, localPort: number) => Promise<UdpTransport>;
} & WasmEndpointOptions;

const WASM_SNI_ENTRY_KEYS = optionKeys<WasmSniEntry>()([
	"serverName",
	"certPem",
	"keyPem",
]);
const WASM_CREATE_SERVER_TLS_KEYS = optionKeys<WasmCreateServerTls>()([
	"certPem",
	"keyPem",
	"allowSelfSigned",
	"commonName",
	"validityDays",
	"sni",
	"unknownSniPolicy",
]);
const WASM_CREATE_SERVER_OPTION_KEYS = optionKeys<WasmCreateServerOptions>()([
	"host",
	"port",
	"tls",
	"onSession",
	"wasm",
	"bind",
	...WASM_ENDPOINT_OPTION_KEYS,
]);
const WASM_TLS_UPDATE_KEYS = optionKeys<
	Parameters<WasmWebTransportServer["updateTls"]>[0]
>()(["certPem", "keyPem", "sni", "sniUpsert", "sniRemove", "unknownSniPolicy"]);
// `caPem` and `serverName` are no server option, but they stay known keys so
// that passing one gets native's E_UNSUPPORTED_ARGUMENT, not "unknown option".
const SERVER_ONLY_REFUSED_KEYS = ["caPem", "serverName"] as const;
const WASM_CERT_UPDATE_KEYS = optionKeys<
	Parameters<WasmWebTransportServer["updateCert"]>[0]
>()(["certPem", "keyPem"]);

/** Wasm/IWA server handle. Not a drop-in for native {@link WebTransportServer}. */
export interface WasmWebTransportServer {
	readonly address: { host: string; port: number };
	/**
	 * Live SHA-256(DER) pin for the current default cert. Updates after
	 * successful TLS mutations.
	 */
	readonly certHashBase64: string;
	updateCert(tls: {
		certPem: string | Uint8Array;
		keyPem: string | Uint8Array;
	}): Promise<void>;
	updateTls(tls: {
		certPem?: string | Uint8Array;
		keyPem?: string | Uint8Array;
		/**
		 * Whole-map replacement. Applied before `sniRemove`/`sniUpsert`. Names are
		 * normalized (trim, trailing dots, IDNA, lowercase) as on the native server;
		 * two entries that normalize alike reject with `E_INVALID_ARGUMENT`.
		 */
		sni?: WasmSniEntry[];
		/** Insert-or-replace individual entries, leaving the rest of the map. Duplicate-after-normalization names in one batch are refused. */
		sniUpsert?: WasmSniEntry[];
		/** Remove individual entries; names match after normalization, so any spelling of an entry removes it. */
		sniRemove?: string[];
		unknownSniPolicy?: "reject" | "default";
	}): Promise<void>;
	/** Replace the whole SNI map (names normalized, duplicates after normalization refused). Prefer the incremental ops for rotation. */
	replaceSniCerts(sni: WasmSniEntry[]): Promise<void>;
	/** Insert or replace one SNI entry without disturbing the others. */
	upsertSniCert(entry: WasmSniEntry): Promise<void>;
	/** Drop one SNI entry, matched after normalization. A name that is not in the map rejects with `E_INVALID_ARGUMENT` naming the normalized form. */
	removeSniCert(serverName: string): Promise<void>;
	setUnknownSniPolicy(policy: "reject" | "default"): Promise<void>;
	tlsSnapshot(): {
		unknownSniPolicy: "reject" | "default";
		defaultCertPresent: boolean;
		sniServerNames: string[];
		defaultCertHashBase64?: string;
	};
	close(): Promise<void>;
	metricsSnapshot(): ReturnType<WasmTransportManager["metricsSnapshot"]>;
	/**
	 * Underlying manager for advanced use.
	 *
	 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
	 */
	unwrap(): WasmTransportManager;
}

function decodePem(value: string | Uint8Array | undefined): string {
	if (value == null) return "";
	return typeof value === "string" ? value : new TextDecoder().decode(value);
}

function decodeSniEntry(entry: WasmSniEntry): {
	serverName: string;
	certPem: string;
	keyPem: string;
} {
	return {
		serverName: entry.serverName,
		certPem: decodePem(entry.certPem),
		keyPem: decodePem(entry.keyPem),
	};
}

/**
 * Surface a failure thrown or rejected by the user's `onSession` callback on
 * the manager's callback channel, matching how the pump reports a synchronous
 * throw. Falls back to the console when no hook is installed, or before the
 * manager exists.
 */
function reportSessionCallbackError(
	manager: WasmTransportManager | null,
	err: unknown,
): void {
	const hook = manager?.onCallbackError;
	if (hook) {
		try {
			hook.call(manager, err);
			return;
		} catch {
			// The hook itself threw — fall through to the console so the
			// original failure is not swallowed.
		}
	}
	console.error("wasm createServer: onSession callback failed:", err);
}

/**
 * Memoize an async factory, keeping only successful results. A failed attempt
 * is dropped so a transient error does not poison every later call, while
 * concurrent callers still share one in-flight attempt.
 *
 * @internal Exported for tests; the retry-after-failure behaviour is otherwise
 * only reachable when the wasm asset genuinely fails to load.
 */
export function memoizeSuccessfulLoad<T>(
	factory: () => Promise<T>,
): () => Promise<T> {
	let inFlight: Promise<T> | null = null;
	return () => {
		if (!inFlight) {
			const attempt = factory();
			inFlight = attempt;
			attempt.catch(() => {
				if (inFlight === attempt) inFlight = null;
			});
		}
		return inFlight;
	};
}

let loadWebWasm = makeWebWasmLoader();

function makeWebWasmLoader(): () => Promise<WasmModule> {
	return memoizeSuccessfulLoad(async () => {
		const spec = "../wasm-dist/web/webtransport_wasm.js";
		try {
			const mod = (await import(spec)) as {
				default?: (input?: unknown) => Promise<unknown>;
			} & WasmModule;
			if (typeof mod.default === "function") {
				await mod.default();
			}
			return mod as WasmModule;
		} catch (cause) {
			throw new Error(
				"prebuilt web wasm module not found: run `bun run build:wasm:dist` in a source checkout, or reinstall the published package (wasm-dist/web)",
				{ cause },
			);
		}
	});
}

/**
 * Load and initialize the browser/IWA wasm-bindgen glue from `wasm-dist/web`.
 * Only a successful load is memoized. Injected modules must already be
 * initialized.
 */
export async function loadWasmWebModule(): Promise<WasmModule> {
	return loadWebWasm();
}

/**
 * @internal Reset the memoized loader. Test-only, and deliberately NOT
 * re-exported from the public `/wasm` entrypoint — import it from this module.
 */
export function resetWasmWebModuleLoaderForTests(): void {
	loadWebWasm = makeWebWasmLoader();
}

class WasmWebTransportServerImpl implements WasmWebTransportServer {
	#manager: WasmTransportManager;
	#host: string;
	#port: number;
	#closed = false;

	constructor(manager: WasmTransportManager, host: string, port: number) {
		this.#manager = manager;
		this.#host = host;
		this.#port = port;
	}

	get address(): { host: string; port: number } {
		return { host: this.#host, port: this.#port };
	}

	get certHashBase64(): string {
		const snap = this.#manager.tlsSnapshot();
		const hash = snap.defaultCertHashBase64;
		if (!hash) {
			throw new WebTransportError(
				E_TLS as ErrorCode,
				"E_TLS: default cert hash unavailable",
			);
		}
		return hash;
	}

	async updateCert(tls: {
		certPem: string | Uint8Array;
		keyPem: string | Uint8Array;
	}): Promise<void> {
		assertTlsArgumentObject(tls, "tls");
		assertKnownKeys(tls, WASM_CERT_UPDATE_KEYS);
		assertCertPairArgument(tls);
		await this.#manager.updateTls({
			certPem: decodePem(tls.certPem),
			keyPem: decodePem(tls.keyPem),
		});
	}

	async updateTls(tls: {
		certPem?: string | Uint8Array;
		keyPem?: string | Uint8Array;
		sni?: WasmSniEntry[];
		sniUpsert?: WasmSniEntry[];
		sniRemove?: string[];
		unknownSniPolicy?: "reject" | "default";
	}): Promise<void> {
		assertTlsArgumentObject(tls, "tls");
		assertNoServerName(tls, "");
		assertNoServerCaPem(tls, "");
		assertKnownKeys(tls, [
			...WASM_TLS_UPDATE_KEYS,
			...SERVER_ONLY_REFUSED_KEYS,
		]);
		assertKnownEntryKeys(tls.sni, WASM_SNI_ENTRY_KEYS, "sni");
		assertKnownEntryKeys(tls.sniUpsert, WASM_SNI_ENTRY_KEYS, "sniUpsert");
		assertTlsUpdateArgument(tls);
		await this.#manager.updateTls({
			certPem: tls.certPem != null ? decodePem(tls.certPem) : undefined,
			keyPem: tls.keyPem != null ? decodePem(tls.keyPem) : undefined,
			sni: tls.sni?.map(decodeSniEntry),
			sniUpsert: tls.sniUpsert?.map(decodeSniEntry),
			sniRemove: tls.sniRemove,
			unknownSniPolicy: tls.unknownSniPolicy,
		});
	}

	async replaceSniCerts(sni: WasmSniEntry[]): Promise<void> {
		assertSniEntriesArgument(sni, "sni", true);
		const snap = this.tlsSnapshot();
		await this.updateTls({
			sni,
			unknownSniPolicy: snap.unknownSniPolicy,
		});
	}

	async upsertSniCert(entry: WasmSniEntry): Promise<void> {
		assertTlsArgumentObject(entry, "entry");
		assertKnownKeys(entry, WASM_SNI_ENTRY_KEYS);
		assertSniEntryArgument(entry, "entry");
		await this.#manager.updateTls({ sniUpsert: [decodeSniEntry(entry)] });
	}

	async removeSniCert(serverName: string): Promise<void> {
		assertServerNameArgument(serverName, "serverName");
		await this.#manager.updateTls({ sniRemove: [serverName] });
	}

	async setUnknownSniPolicy(policy: "reject" | "default"): Promise<void> {
		validateUnknownSniPolicy(policy, true);
		await this.#manager.updateTls({ unknownSniPolicy: policy });
	}

	tlsSnapshot() {
		return this.#manager.tlsSnapshot();
	}

	async close(): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		await this.#manager.close();
	}

	metricsSnapshot() {
		return this.#manager.metricsSnapshot();
	}

	unwrap(): WasmTransportManager {
		return this.#manager;
	}
}

/**
 * Async plug-and-play WebTransport server for Chromium IWA + Direct Sockets.
 *
 * Import from `@webtransport-bun/webtransport/wasm` only — not interchangeable
 * with the root native sync `createServer`.
 *
 * @example
 * ```ts
 * import { createServer } from "@webtransport-bun/webtransport/wasm";
 * const server = await createServer({
 *   port: 4433,
 *   tls: { allowSelfSigned: true },
 *   onSession: async (session) => {
 *     for await (const d of session.incomingDatagrams()) {
 *       await session.sendDatagram(d);
 *     }
 *   },
 * });
 * // pin clients to server.certHashBase64
 * await server.close();
 * ```
 */
export async function createServer(
	opts: WasmCreateServerOptions,
): Promise<WasmWebTransportServer> {
	assertKnownKeys(opts, WASM_CREATE_SERVER_OPTION_KEYS);
	assertNoServerName(opts.tls, "tls.");
	assertNoServerCaPem(opts.tls, "tls.");
	assertKnownKeys(
		opts.tls,
		[...WASM_CREATE_SERVER_TLS_KEYS, ...SERVER_ONLY_REFUSED_KEYS],
		"tls",
	);
	assertKnownEntryKeys(opts.tls?.sni, WASM_SNI_ENTRY_KEYS, "tls.sni");
	assertPemArgument(opts.tls?.certPem, "tls.certPem");
	assertPemArgument(opts.tls?.keyPem, "tls.keyPem");
	assertSniEntriesArgument(opts.tls?.sni, "tls.sni");
	validateUnknownSniPolicy(opts.tls?.unknownSniPolicy);
	assertBooleanOption(opts.tls?.allowSelfSigned, "tls.allowSelfSigned");
	assertBooleanOption(opts.debug, "debug");
	assertFunctionOption(opts.onSession, "onSession", true);
	assertFunctionOption(opts.log, "log", false);
	assertCertGenerationOptions(
		opts.tls?.commonName,
		opts.tls?.validityDays,
		"tls.",
	);
	if (!Number.isInteger(opts.port) || opts.port < 0 || opts.port > 65535) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: port must be an integer in 0..65535 (0 selects an ephemeral port)",
		);
	}

	const certPem = decodePem(opts.tls.certPem);
	const keyPem = decodePem(opts.tls.keyPem);
	const hasPem = certPem.trim().length > 0 && keyPem.trim().length > 0;
	if (certPem.trim().length > 0 !== keyPem.trim().length > 0) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted",
		);
	}
	if (!hasPem && opts.tls.allowSelfSigned !== true) {
		throw new WebTransportError(
			E_TLS as ErrorCode,
			"E_TLS: certPem/keyPem required (or set tls.allowSelfSigned=true to generate)",
		);
	}

	const bindHost = normalizeBindHost(opts.host ?? "127.0.0.1");
	if ("error" in bindHost) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: ${bindHost.error}`,
		);
	}
	const { host } = bindHost;
	const bind =
		opts.bind ??
		((localAddress: string, localPort: number) =>
			DirectSocketsUdpTransport.bind(localAddress, localPort));

	if (
		!opts.bind &&
		typeof (globalThis as { UDPSocket?: unknown }).UDPSocket !== "function"
	) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: UDPSocket unavailable — wasm createServer requires a Chromium Isolated Web App with Direct Sockets (or inject opts.bind for tests)",
		);
	}

	const wasm = opts.wasm ?? (await loadWasmWebModule());

	const {
		host: _h,
		port: _p,
		tls,
		onSession,
		wasm: _w,
		bind: _b,
		log,
		debug,
		...endpointOpts
	} = opts;

	let manager: WasmTransportManager | null = null;
	try {
		const started = await serveOverUdp(wasm, bind, {
			localAddress: host,
			localPort: opts.port,
			commonName: tls.commonName ?? "localhost",
			validityDays: tls.validityDays ?? 14,
			...(hasPem ? { certPem, keyPem } : {}),
			onSession: (session: WasmSession) => {
				// A synchronous throw is contained by the pump and surfaced on
				// the manager's callback channel. An async rejection is not, so
				// route it to the same place instead of letting it escape as an
				// unhandled rejection.
				try {
					const result = onSession(toWasmServerSession(session));
					if (result) {
						void Promise.resolve(result).catch((err) => {
							reportSessionCallbackError(manager, err);
						});
					}
				} catch (err) {
					reportSessionCallbackError(manager, err);
				}
			},
			log,
			debug,
			...endpointOpts,
		});
		manager = started.manager;

		if (tls.sni?.length || tls.unknownSniPolicy) {
			await manager.updateTls({
				sni: tls.sni?.map((e) => ({
					serverName: e.serverName,
					certPem: decodePem(e.certPem),
					keyPem: decodePem(e.keyPem),
				})),
				unknownSniPolicy: tls.unknownSniPolicy,
			});
		}

		const hash =
			manager.tlsSnapshot().defaultCertHashBase64 ?? started.certHashBase64;
		if (!hash) {
			throw new WebTransportError(
				E_TLS as ErrorCode,
				"E_TLS: server started without a default cert hash",
			);
		}

		return new WasmWebTransportServerImpl(manager, host, started.localPort);
	} catch (err) {
		// Teardown is synchronous; the ticket-persistence promise reports its
		// own failures and must not replace the startup error being rethrown.
		void manager?.close();
		throw err;
	}
}

/** Alias that makes the IWA/async contract unmistakable next to native createServer. */
export const createIwaServer = createServer;
