import {
	assertFunctionOption,
	assertKnownKeys,
	assertRequiredContainer,
	optionKeys,
} from "../../shared/options/options.js";
import type { WebTransportLike } from "../../shared/shared.js";
import type { TicketStoreHost, WasmModule } from "../endpoint/endpoint.js";
import { WasmWebTransport } from "../facade/wasm-webtransport.js";
import { wasmToWebTransportLike } from "../facade/webtransport-like-wasm.js";
import type { WasmTransportManager } from "../manager/manager.js";
import { invalidOption } from "../options-defaults.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import { captureFields, captureWasmConnectOptions } from "./capture-options.js";
import { connectWasm, type WasmConnectOptions } from "./connect.js";
import { WASM_CONNECT_OPTION_KEYS } from "./connect-options.js";

/**
 * True when the wasm backend should be used (Direct Sockets available).
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export function isWasmRuntime(): boolean {
	return (
		typeof (globalThis as { UDPSocket?: unknown }).UDPSocket !== "undefined"
	);
}

export type BackendKind = "native" | "wasm";

/**
 * W3C `WebTransportConnectionStats` as the wasm engine reports it. quinn-proto
 * counts no expired or lost datagrams, so those members are never present;
 * `droppedIncoming` counts every inbound datagram of the session that was
 * dropped before the application read it (over the ingress rate, over the
 * queued-byte budget, or pushed out of the facade's datagram queue).
 */
export type WasmConnectionStats = {
	bytesSent: number;
	bytesReceived: number;
	packetsSent: number;
	packetsReceived: number;
	datagrams: {
		droppedIncoming: number;
		expiredIncoming?: number;
		expiredOutgoing?: number;
		lostOutgoing?: number;
	};
};

/**
 * The backend this runtime would use (`"wasm"` where {@link isWasmRuntime}
 * is true, else `"native"`).
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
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
	opts = captureWasmConnectOptions(opts, WASM_CONNECT_OPTION_KEYS);
	// connectWasm checks every option before it dials and applies the
	// connect-time ones; the facade takes only what applies to a wrapper.
	const wrapOptions = {
		strictW3CErrors: opts.strictW3CErrors,
		datagramsReadableType: opts.datagramsReadableType,
	};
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
				new WasmWebTransport(session, wrapOptions),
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
				await manager.close();
			} catch {}
		}
		throw error;
	}
}

/**
 * Construction args for the wasm side of {@link createUnifiedClient}: the
 * positional arguments of {@link connectWasmUnified} plus every
 * {@link WasmConnectOptions} field, so the two cannot drift apart.
 */
export interface WasmClientArgs extends WasmConnectOptions {
	kind: "wasm";
	wasm: WasmModule;
	udp: UdpTransport;
	authority: string;
	addr?: string;
	peerAddr?: string;
}

/** Construction args for the native side of {@link createUnifiedClient}. */
export interface NativeClientArgs {
	kind: "native";
	/** Wraps an already-constructed native W3C `WebTransport` instance. */
	create: () => WebTransportLike;
}

const WASM_CLIENT_ARGS_KEYS = optionKeys<WasmClientArgs>()([
	"kind",
	"wasm",
	"udp",
	"authority",
	"addr",
	"peerAddr",
	...WASM_CONNECT_OPTION_KEYS,
]);
const NATIVE_CLIENT_ARGS_KEYS = optionKeys<NativeClientArgs>()([
	"kind",
	"create",
]);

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
	assertRequiredContainer(args);
	const kind = args.kind;
	if (kind !== "wasm" && kind !== "native") {
		throw invalidOption(
			kind === null
				? "kind must not be null"
				: 'kind must be "native" or "wasm"',
		);
	}
	if (kind === "wasm") {
		args = captureFields(args, WASM_CLIENT_ARGS_KEYS, kind);
		assertKnownKeys(
			args,
			WASM_CLIENT_ARGS_KEYS,
			undefined,
			args.strictW3CErrors === true,
		);
		const {
			kind: _kind,
			wasm,
			udp,
			authority,
			addr,
			peerAddr,
			...options
		} = args;
		return connectWasmUnified(wasm, udp, authority, addr, peerAddr, options);
	}
	assertKnownKeys(args, NATIVE_CLIENT_ARGS_KEYS);
	const create = args.create;
	assertFunctionOption(create, "create", true);
	return create.call(args);
}
