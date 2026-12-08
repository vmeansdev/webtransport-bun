// Plug-and-play wasm server for Chromium Isolated Web Apps + Direct Sockets.
// Distinct from the root native `createServer` (sync, napi addon).

import {
	serveOverUdp,
	type WasmEndpointOptions,
	type WasmSession,
	type WasmTransportManager,
} from "../backend.js";
import type { WasmModule } from "../backend-wasm.js";
import { DirectSocketsUdpTransport } from "../direct-sockets.js";
import {
	E_INVALID_ARGUMENT,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	type ErrorCode,
	WebTransportError,
} from "../errors.js";
import type { UdpTransport } from "../wasm-relay.js";
import {
	toWasmServerSession,
	type WasmServerSession,
} from "../wasm-server-session.js";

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
	/** Common name for generated certs (default "localhost"). */
	commonName?: string;
	/** Validity days for generated certs (default 14, clamped by wasm). */
	validityDays?: number;
	/** SNI entries; names are normalized as on the native server (see `updateTls`). */
	sni?: WasmSniEntry[];
	unknownSniPolicy?: "reject" | "default";
};

export type WasmCreateServerOptions = {
	/** Bind host. Default "127.0.0.1" (IWA loopback-friendly). */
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
	/** Underlying manager for advanced use. */
	unwrap(): WasmTransportManager;
}

export function decodePem(value: string | Uint8Array | undefined): string {
	if (value == null) return "";
	return typeof value === "string" ? value : new TextDecoder().decode(value);
}

export function decodeSniEntry(entry: WasmSniEntry): {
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
export function reportSessionCallbackError(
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
