// Backend selection + a high-level WebTransport facade over the wasm endpoint.
//
// The native Node-API addon path stays in index.ts. In a browser / Isolated Web
// App (where `UDPSocket` exists) the wasm backend is used instead, fed by a
// `UdpTransport` (Direct Sockets in production, InMemoryRelay in tests).

export { connectWasm, type WasmConnectOptions } from "./client/connect.js";
/** @internal */
export { validateWasmConnectOptions } from "./client/connect-options.js";
export { WasmTransportManager } from "./manager/manager.js";
export { normalizeWasmEndpointOptions } from "./options.js";
export {
	DEFAULT_WASM_LIMITS,
	DEFAULT_WASM_RATE_LIMITS,
	WASM_ENDPOINT_OPTION_KEYS,
	type WasmEndpointOptions,
	type WasmLimitsOptions,
	type WasmNormalizedEndpointOptions,
	type WasmNormalizedLimits,
} from "./options-defaults.js";
export type { WasmPayloadReservation } from "./manager/reservations.js";
/** @internal */
export { assertCertGenerationOptions } from "./server/server.js";
export { createWasmServer, serveOverUdp } from "./server/server.js";
export { WasmSession } from "./session/session.js";
export { WasmStream } from "./session/stream.js";
export {
	type BackendKind,
	connectWasmUnified,
	createUnifiedClient,
	isWasmRuntime,
	type NativeClientArgs,
	selectBackend,
	type WasmClientArgs,
	type WasmConnectionStats,
} from "./client/unified.js";
export {
	MemoryTicketStoreHost,
	type TicketStoreHost,
} from "./endpoint/endpoint.js";
export {
	FileTicketStoreHost,
	IndexedDBTicketStoreHost,
} from "./client/ticket-store-hosts.js";
export type {
	MetricsSnapshot,
	SessionMetricsSnapshot,
	WasmNormalizedRateLimits,
	WasmRateLimitOptions,
} from "../shared/types.js";
export {
	__resetWasmClientPoolForTests,
	wasmClientPoolMetricsSnapshot,
} from "./client/wasm-endpoint-pool.js";
export {
	toWasmServerSession,
	WasmServerSession,
} from "./server/wasm-server-session.js";
export { WasmWebTransport } from "./facade/wasm-webtransport.js";
