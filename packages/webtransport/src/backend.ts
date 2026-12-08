// Backend selection + a high-level WebTransport facade over the wasm endpoint.
//
// The native Node-API addon path stays in index.ts. In a browser / Isolated Web
// App (where `UDPSocket` exists) the wasm backend is used instead, fed by a
// `UdpTransport` (Direct Sockets in production, InMemoryRelay in tests).

export { connectWasm, type WasmConnectOptions } from "./backend/connect.js";
/** @internal */
export { validateWasmConnectOptions } from "./backend/connect-options.js";
export { WasmTransportManager } from "./backend/manager.js";
export { normalizeWasmEndpointOptions } from "./backend/options.js";
export {
	DEFAULT_WASM_LIMITS,
	DEFAULT_WASM_RATE_LIMITS,
	WASM_ENDPOINT_OPTION_KEYS,
	type WasmEndpointOptions,
	type WasmLimitsOptions,
	type WasmNormalizedEndpointOptions,
	type WasmNormalizedLimits,
} from "./backend/options-defaults.js";
export type { WasmPayloadReservation } from "./backend/reservations.js";
/** @internal */
export { assertCertGenerationOptions } from "./backend/server.js";
export { createWasmServer, serveOverUdp } from "./backend/server.js";
export { WasmSession } from "./backend/session.js";
export { WasmStream } from "./backend/stream.js";
export {
	type BackendKind,
	connectWasmUnified,
	createUnifiedClient,
	isWasmRuntime,
	type NativeClientArgs,
	selectBackend,
	type WasmClientArgs,
	type WasmConnectionStats,
} from "./backend/unified.js";
export { MemoryTicketStoreHost, type TicketStoreHost } from "./backend-wasm.js";
export {
	FileTicketStoreHost,
	IndexedDBTicketStoreHost,
} from "./ticket-store-hosts.js";
export type {
	MetricsSnapshot,
	SessionMetricsSnapshot,
	WasmNormalizedRateLimits,
	WasmRateLimitOptions,
} from "./types.js";
export {
	__resetWasmClientPoolForTests,
	wasmClientPoolMetricsSnapshot,
} from "./wasm-endpoint-pool.js";
export {
	toWasmServerSession,
	WasmServerSession,
} from "./wasm-server-session.js";
export { WasmWebTransport } from "./wasm-webtransport.js";
