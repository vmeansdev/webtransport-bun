import {
	serveOverUdp,
	type WasmEndpointOptions,
	type WasmSession,
	type WasmTransportManager,
} from "./backend.js";
import type { WasmModule } from "./backend-wasm.js";
import { DirectSocketsUdpTransport } from "./direct-sockets.js";
import {
	E_INVALID_ARGUMENT,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	type ErrorCode,
	WebTransportError,
} from "./errors.js";
import {
	decodePem,
	decodeSniEntry,
	loadWasmWebModule,
	reportSessionCallbackError,
	type WasmCreateServerOptions,
	type WasmCreateServerTls,
	type WasmSniEntry,
	type WasmWebTransportServer,
} from "./wasm/create-server-loader.js";
import type { UdpTransport } from "./wasm-relay.js";
import {
	toWasmServerSession,
	type WasmServerSession,
} from "./wasm-server-session.js";

export {
	loadWasmWebModule,
	type WasmCreateServerOptions,
	type WasmCreateServerTls,
	type WasmSniEntry,
	type WasmWebTransportServer,
};
/** @internal */
export {
	memoizeSuccessfulLoad,
	resetWasmWebModuleLoaderForTests,
} from "./wasm/create-server-loader.js";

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
		const snap = this.tlsSnapshot();
		await this.updateTls({
			sni,
			unknownSniPolicy: snap.unknownSniPolicy,
		});
	}

	async upsertSniCert(entry: WasmSniEntry): Promise<void> {
		await this.#manager.updateTls({ sniUpsert: [decodeSniEntry(entry)] });
	}

	async removeSniCert(serverName: string): Promise<void> {
		await this.#manager.updateTls({ sniRemove: [serverName] });
	}

	async setUnknownSniPolicy(policy: "reject" | "default"): Promise<void> {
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

	const host = opts.host ?? "127.0.0.1";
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
