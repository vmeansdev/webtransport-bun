import { E_INVALID_ARGUMENT, WebTransportError } from "../../shared/errors.js";
import type { UdpTransport } from "../transport/wasm-relay.js";
import {
	clientConstructionError,
	isConstructorOptions,
	type WasmClientTrust,
	type WasmEndpointConstructorOptions,
	type WasmModule,
	type WasmSessionEvents,
	wasmTlsRefusalCode,
} from "./endpoint-types.js";

export type EndpointFactory<T> = (
	wasm: WasmModule,
	udp: UdpTransport,
	eid: number,
	events: WasmSessionEvents,
) => T;

/** What the engine answers for an `addr` or `peerAddr` it cannot parse. */
const ENDPOINT_ADDRESS_ERRORS = new Set([
	"addr missing",
	"peerAddr missing",
	"invalid addr or peerAddr",
]);

const DEFAULT_ENDPOINT_OPTIONS: WasmEndpointConstructorOptions = {
	limits: {
		maxSessions: 2000,
		maxHandshakesInFlight: 200,
		maxStreamsPerSessionBidi: 200,
		maxStreamsPerSessionUni: 200,
		maxStreamsGlobal: 50_000,
		maxDatagramSize: 1200,
		maxQueuedBytesGlobal: 512 * 1024 * 1024,
		maxQueuedBytesPerSession: 2 * 1024 * 1024,
		maxQueuedBytesPerStream: 256 * 1024,
		backpressureTimeoutMs: 5_000,
		handshakeTimeoutMs: 10_000,
		idleTimeoutMs: 60_000,
	},
	rateLimits: {
		handshakesPerSec: 20,
		handshakesBurst: 40,
		streamOpensPerSec: 200,
		streamOpensBurst: 400,
		datagramsIngressPerSec: 2000,
		datagramsIngressBurst: 5000,
	},
};

export function createEndpointWithFactory<T>(
	build: EndpointFactory<T>,
	wasm: WasmModule,
	udp: UdpTransport,
	isServer: boolean,
	addr: string,
	peerAddr: string,
	optionsOrEvents: WasmEndpointConstructorOptions | WasmSessionEvents = {},
	events: WasmSessionEvents = {},
): T {
	const options = isConstructorOptions(optionsOrEvents)
		? optionsOrEvents
		: DEFAULT_ENDPOINT_OPTIONS;
	const sessionEvents = isConstructorOptions(optionsOrEvents)
		? events
		: optionsOrEvents;
	const parsed = JSON.parse(
		wasm.wt_new_endpoint_with_options(
			JSON.stringify({ isServer, addr, peerAddr, ...options }),
		),
	) as { eid?: number; error?: string };
	if (parsed.error || parsed.eid == null) {
		if (ENDPOINT_ADDRESS_ERRORS.has(parsed.error ?? "")) {
			throw new WebTransportError(
				E_INVALID_ARGUMENT,
				`E_INVALID_ARGUMENT: addr and peerAddr must be socket addresses such as "127.0.0.1:4433" or "[::1]:4433", got ${JSON.stringify(addr)} and ${JSON.stringify(peerAddr)}`,
			);
		}
		if (wasmTlsRefusalCode(parsed.error ?? "") !== undefined) {
			throw clientConstructionError(parsed.error);
		}
		throw new Error(
			`wt_new_endpoint failed: ${parsed.error ?? "unknown error"}`,
		);
	}
	return build(wasm, udp, parsed.eid, sessionEvents);
}

export function createClientWithFactory<T>(
	build: EndpointFactory<T>,
	wasm: WasmModule,
	udp: UdpTransport,
	addr: string,
	peerAddr: string,
	trust: WasmClientTrust,
	optionsOrEvents: WasmEndpointConstructorOptions | WasmSessionEvents = {},
	events: WasmSessionEvents = {},
): T {
	const options = isConstructorOptions(optionsOrEvents)
		? optionsOrEvents
		: DEFAULT_ENDPOINT_OPTIONS;
	const sessionEvents = isConstructorOptions(optionsOrEvents)
		? events
		: optionsOrEvents;
	const parsed = JSON.parse(
		wasm.wt_new_client_with_options(
			JSON.stringify({
				addr,
				peerAddr,
				...trust,
				...options,
			}),
		),
	) as { eid?: number; error?: string };
	if (parsed.error || parsed.eid == null) {
		throw clientConstructionError(parsed.error);
	}
	return build(wasm, udp, parsed.eid, sessionEvents);
}
