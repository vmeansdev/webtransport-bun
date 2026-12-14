// Browser / Isolated Web App entrypoint: `@webtransport-bun/webtransport/wasm`.
//
// Plug-and-play: `await createServer({ port, tls, onSession })` auto-loads
// `wasm-dist/web`, binds Direct Sockets, and returns a WasmWebTransportServer.
// Lower-level APIs still accept an injected {@link WasmModule} for tests/custom hosts.
//
// SEMVER (coupled 1.0). Two separate things, which earlier wording conflated:
//
//   Export list — FROZEN. Every name below is pinned by
//   `packages/webtransport/test/cross-engine/public-surface-contract.test.ts`; removing or
//   renaming one is a breaking change needing a major bump, exactly as on the
//   root entrypoint. Additive names still need the frozen list updated.
//
//   Engine internals — `@experimental`. The raw `WasmModule` ABI, the
//   WasmSession/WasmStream constructors and handle fields, WasmTransportManager
//   (beyond close()/metricsSnapshot()/setLog() of the manager serveOverUdp
//   and connectWasm return),
//   unwrap(), WasmSessionEvents, WasmCertModule, WasmCertRotator,
//   selectBackend, isWasmRuntime, validateWasmWebTransportOptions and the W3C*
//   helpers are tagged in their TSDoc and
//   listed in docs/SPEC.md, "Experimental surfaces": they may change in a minor.
//
//   Stability label — still `candidate`. docs/release-status.json marks *both*
//   `native` and `wasm` as `candidate`; `/wasm` becomes `stable` only once its
//   required claims (chromium-wasm-interop, iwa-direct-sockets,
//   wasm-dynamic-qpack, wasm-multi-session, wasm-0rtt, wasm-facade-parity)
//   pass. Until then behavior under those gates may still change.
//
// The cross-backend subset that is contract-tested on native *and* wasm is
// `/portable`, not this module. See docs/WASM_1.0_PLAN.md.

import type { WasmModule } from "./wasm/endpoint/endpoint.js";

export {
	type BackendKind,
	connectWasm,
	connectWasmUnified,
	createUnifiedClient,
	createWasmServer,
	DEFAULT_WASM_LIMITS,
	DEFAULT_WASM_RATE_LIMITS,
	FileTicketStoreHost,
	IndexedDBTicketStoreHost,
	isWasmRuntime,
	MemoryTicketStoreHost,
	type NativeClientArgs,
	normalizeWasmEndpointOptions,
	selectBackend,
	serveOverUdp,
	type TicketStoreHost,
	toWasmServerSession,
	type WasmClientArgs,
	type WasmConnectOptions,
	type WasmEndpointOptions,
	type WasmLimitsOptions,
	type WasmNormalizedEndpointOptions,
	type WasmNormalizedLimits,
	type WasmNormalizedRateLimits,
	type WasmRateLimitOptions,
	WasmServerSession,
	type WasmSession,
	type WasmStream,
	WasmTransportManager,
	WasmWebTransport,
	wasmClientPoolMetricsSnapshot,
} from "./wasm/api.js";
export type {
	WasmModule,
	WasmSessionEvents,
} from "./wasm/endpoint/endpoint.js";
export type {
	WebTransportLike,
	WtBidiStream,
	WtCloseInfo,
} from "./shared/shared.js";
export type { WebTransportCongestionControl } from "./shared/types.js";
export type { LogEvent } from "./shared/user-log.js";
export {
	createW3CMappedError,
	normalizeW3CBrowserName,
	validateW3CClientOptions,
	type W3CClientOptionSurface,
	type W3CCongestionControl,
	type W3CDatagramsReadableType,
} from "./shared/options/w3c-client-options.js";
export {
	createIwaServer,
	createServer,
	loadWasmWebModule,
	type WasmCreateServerOptions,
	type WasmCreateServerTls,
	type WasmSniEntry,
	type WasmWebTransportServer,
} from "./wasm/server/wasm-create-server.js";
export {
	validateWasmWebTransportOptions,
	type WasmWebTransportOptions,
	WasmWebTransportSendGroup,
} from "./wasm/facade/wasm-webtransport.js";

/**
 * Load the prebuilt Node/Bun wasm-bindgen module shipped with the npm package
 * (`wasm-dist/node`). In a source checkout, produce it first with
 * `bun run build:wasm:dist`. Browser/IWA consumers should prefer
 * {@link createServer} / {@link loadWasmWebModule} (`wasm-dist/web`).
 */
export async function loadWasmModule(): Promise<WasmModule> {
	// Computed specifier: the artifact is created at build/publish time, so the
	// type-checker must not try to resolve it statically.
	const spec = "../wasm-dist/node/webtransport_wasm.js";
	try {
		return (await import(spec)) as unknown as WasmModule;
	} catch (cause) {
		// Missing and broken artifacts both land here (a glue file that still
		// imports "env" fails with a module-not-found error of its own), so the
		// underlying reason has to be part of the message.
		// Bun's ResolveMessage carries a message but is not an Error.
		const message = (cause as { message?: unknown } | null)?.message;
		const reason = typeof message === "string" ? message : String(cause);
		throw new Error(
			`prebuilt wasm module could not be loaded (${reason}): run \`bun run build:wasm:dist\` in a source checkout, or reinstall the published package`,
			{ cause },
		);
	}
}
export { DirectSocketsUdpTransport } from "./wasm/transport/direct-sockets.js";
export {
	type GeneratedCert,
	generateCert,
	serverCertificateHashes,
	type WasmCertModule,
	WasmCertRotator,
} from "./wasm/server/wasm-cert.js";
export {
	InMemoryRelay,
	type UdpTransport,
} from "./wasm/transport/wasm-relay.js";

export type {
	FacadeReceiveStream,
	WebTransportReceiveStreamStats,
	WebTransportSendStream,
	WebTransportSendStreamStats,
} from "./shared/facade-streams.js";
