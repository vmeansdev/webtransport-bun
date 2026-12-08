import type { TicketStoreHost, WasmModule } from "../backend-wasm.js";
import type { WebTransportLike } from "../shared.js";
import type { WasmRateLimitOptions } from "../types.js";
import { validateW3CClientOptions } from "../w3c-client-options.js";
import type { UdpTransport } from "../wasm-relay.js";
import { WasmWebTransport } from "../wasm-webtransport.js";
import { wasmToWebTransportLike } from "../webtransport-like-wasm.js";
import { connectWasm, type WasmConnectOptions } from "./connect.js";
import type { WasmTransportManager } from "./manager.js";
import type { WasmLimitsOptions } from "./options-defaults.js";

/** True when the wasm backend should be used (Direct Sockets available). */
export function isWasmRuntime(): boolean {
	return (
		typeof (globalThis as { UDPSocket?: unknown }).UDPSocket !== "undefined"
	);
}

export type BackendKind = "native" | "wasm";

export function selectBackend(): BackendKind {
	return isWasmRuntime() ? "wasm" : "native";
}

/**
 * Connect over the wasm backend and present the session through the shared
 * {@link WebTransportLike} contract. The returned `transport` is backend
 * agnostic; `manager` is exposed so callers can `close()` the endpoint.
 */
export async function connectWasmUnified(
	wasm: WasmModule,
	udp: UdpTransport,
	authority: string,
	addr = "127.0.0.1:0",
	peerAddr = "127.0.0.1:443",
	opts: WasmConnectOptions = {},
): Promise<{ transport: WebTransportLike; manager: WasmTransportManager }> {
	// The facade validates these in its constructor, which is too late: by then
	// the session is established. Check them before anything is dialed.
	const facadeOptions = {
		allowPooling: opts.allowPooling,
		requireUnreliable: opts.requireUnreliable,
		congestionControl: opts.congestionControl,
		strictW3CErrors: opts.strictW3CErrors,
		datagramsReadableType: opts.datagramsReadableType,
	};
	validateW3CClientOptions(facadeOptions, opts.strictW3CErrors);
	const { session, manager } = await connectWasm(
		wasm,
		udp,
		authority,
		addr,
		peerAddr,
		opts,
	);
	try {
		return {
			transport: wasmToWebTransportLike(
				new WasmWebTransport(session, facadeOptions),
			),
			manager,
		};
	} catch (error) {
		// Wrapping should not fail after the checks above, but if it does the
		// caller has no handle on what was created, so tear it down.
		try {
			session.close();
		} catch {}
		if (opts.allowPooling !== true) {
			try {
				void manager.close().catch(() => {});
			} catch {}
		}
		throw error;
	}
}

/** Construction args for the wasm side of {@link createUnifiedClient}. */
export interface WasmClientArgs {
	kind: "wasm";
	wasm: WasmModule;
	udp: UdpTransport;
	authority: string;
	addr?: string;
	peerAddr?: string;
	/** Pin the server cert by base64 SHA-256 hash(es). See {@link WasmConnectOptions}. */
	certHashBase64?: string;
	limits?: WasmLimitsOptions;
	rateLimits?: WasmRateLimitOptions;
	wtMaxSessions?: number;
	/** Opt-in QUIC TLS 1.3 early data (default false). */
	enable0Rtt?: boolean;
	/**
	 * Share the process-local 0-RTT ticket store across Wasm endpoints in this
	 * process. Same semantics as {@link WasmConnectOptions.shareProcess0RttTicketStore}.
	 */
	shareProcess0RttTicketStore?: boolean;
	qpackMaxTableCapacity?: number;
	qpackBlockedStreams?: number;
	enableDynamicQpack?: boolean;
	/**
	 * Optional JS host for 0-RTT ticket hydrate/dump. Auto-dumps on manager
	 * close; `dumpTicketsToHost` remains available for explicit dump after NST.
	 */
	ticketStore?: TicketStoreHost;
	allowPooling?: boolean;
	requireUnreliable?: boolean;
	congestionControl?: "default" | "throughput" | "low-latency";
	strictW3CErrors?: boolean;
	datagramsReadableType?: "bytes" | "default";
}

/** Construction args for the native side of {@link createUnifiedClient}. */
export interface NativeClientArgs {
	kind: "native";
	/** Wraps an already-constructed native W3C `WebTransport` instance. */
	create: () => WebTransportLike;
}

/**
 * Selector factory: yield a backend-agnostic {@link WebTransportLike} for the
 * current runtime. The wasm and native sides take different construction args
 * (module/udp vs a native-instance factory) — both yield the same contract.
 *
 * Wasm returns `{ transport, manager }` so callers can
 * `manager.dumpTicketsToHost(authority)` when a {@link TicketStoreHost} is set.
 * Native returns the transport alone.
 */
export async function createUnifiedClient(
	args: WasmClientArgs,
): Promise<{ transport: WebTransportLike; manager: WasmTransportManager }>;
export async function createUnifiedClient(
	args: NativeClientArgs,
): Promise<WebTransportLike>;
export async function createUnifiedClient(
	args: WasmClientArgs | NativeClientArgs,
): Promise<
	| WebTransportLike
	| { transport: WebTransportLike; manager: WasmTransportManager }
> {
	if (args.kind === "wasm") {
		return connectWasmUnified(
			args.wasm,
			args.udp,
			args.authority,
			args.addr,
			args.peerAddr,
			{
				certHashBase64: args.certHashBase64,
				limits: args.limits,
				rateLimits: args.rateLimits,
				wtMaxSessions: args.wtMaxSessions,
				enable0Rtt: args.enable0Rtt,
				shareProcess0RttTicketStore: args.shareProcess0RttTicketStore,
				qpackMaxTableCapacity: args.qpackMaxTableCapacity,
				qpackBlockedStreams: args.qpackBlockedStreams,
				enableDynamicQpack: args.enableDynamicQpack,
				ticketStore: args.ticketStore,
				allowPooling: args.allowPooling,
				requireUnreliable: args.requireUnreliable,
				congestionControl: args.congestionControl,
				strictW3CErrors: args.strictW3CErrors,
				datagramsReadableType: args.datagramsReadableType,
			},
		);
	}
	return args.create();
}
