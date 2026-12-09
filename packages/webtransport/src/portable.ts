// Portable WebTransport server entrypoint: `@webtransport-bun/webtransport/portable`.
//
// One async `createServer` that runs the same server code on the native addon
// (Bun/Node/Deno) and on wasm (Chromium Isolated Web App + Direct Sockets).
//
// WEB-SAFETY: this module must stay loadable inside an IWA, so it must never
// statically import `node:*`. The native branch — and only the native branch —
// pulls in `./portable-native.js` through a dynamic import.

import { type BackendKind, selectBackend } from "./wasm/api.js";
import type { WasmModule } from "./wasm/endpoint/endpoint.js";
import { E_INVALID_ARGUMENT, WebTransportError } from "./shared/errors.js";
import {
	assertBooleanOption,
	assertFunctionOption,
	assertKnownKeys,
	assertRequiredContainer,
	optionKeys,
} from "./shared/options/options.js";
import type {
	PortableCreateServerOptions,
	PortableLimits,
	PortableLogEvent,
	PortableServer,
	PortableTlsOptions,
} from "./portable/portable-types.js";
import {
	assertNoServerCaPem,
	assertNoServerName,
} from "./shared/options/server-tls-args.js";
import type { WasmWebTransportOptions } from "./wasm/facade/wasm-webtransport.js";

export type { BackendKind };
export type {
	PortableCreateServerOptions,
	PortableLimits,
	PortableLogEvent,
	PortableServer,
	PortableServerSession,
	PortableStreamOpenOptions,
	PortableTlsOptions,
	PortableWasmModule,
} from "./portable/portable-types.js";

const WASM_WARN_EVENTS = new Set([
	"handshake_failed",
	"limit_exceeded",
	"rate_limited",
	"ticket_persist_failed",
	"tls_update_failed",
]);

/** Give a wasm `{ type, ...fields }` event the portable `level` and `msg`. */
function wasmLogEventToPortable(event: {
	type: string;
	[key: string]: unknown;
}): PortableLogEvent {
	const detail = typeof event.detail === "string" ? event.detail : undefined;
	return {
		...event,
		type: event.type,
		level: WASM_WARN_EVENTS.has(event.type) ? "warn" : "info",
		msg: detail ? `${event.type}: ${detail}` : event.type,
		// An event that already speaks the native shape keeps its own text.
		...(typeof event.msg === "string"
			? { level: event.level as PortableLogEvent["level"], msg: event.msg }
			: {}),
	};
}

const PORTABLE_OPTION_KEYS = optionKeys<PortableCreateServerOptions>()([
	"backend",
	"host",
	"port",
	"tls",
	"limits",
	"onSession",
	"log",
	"debug",
	"wasmOptions",
	"wasmModule",
	"wasmBind",
]);
const PORTABLE_TLS_KEYS = optionKeys<PortableTlsOptions>()([
	"certPem",
	"keyPem",
	"allowSelfSigned",
]);
const PORTABLE_LIMITS_KEYS = optionKeys<PortableLimits>()([
	"maxStreamsPerSessionBidi",
	"maxStreamsGlobal",
	"backpressureTimeoutMs",
	"streamIdleWarningMs",
]);
const WASM_FACADE_OPTION_KEYS = optionKeys<WasmWebTransportOptions>()([
	"strictW3CErrors",
	"datagramsReadableType",
]);

/**
 * Start a WebTransport server on whichever backend the runtime provides.
 *
 * @example
 * ```ts
 * import { createServer } from "@webtransport-bun/webtransport/portable";
 * const server = await createServer({
 *   port: 4433,
 *   // PEM works on both backends; `allowSelfSigned: true` is wasm-only.
 *   tls: { certPem, keyPem },
 *   onSession: async (session) => {
 *     for await (const d of session.incomingDatagrams()) {
 *       await session.sendDatagram(d);
 *     }
 *   },
 * });
 * ```
 */
export async function createServer(
	opts: PortableCreateServerOptions,
): Promise<PortableServer> {
	assertRequiredContainer(opts);
	assertRequiredContainer(opts.tls, "tls");
	assertKnownKeys(opts, PORTABLE_OPTION_KEYS);
	// Neither is a portable option, but both get the code the root and wasm
	// servers refuse them with rather than "unknown option".
	assertNoServerName(opts.tls, "tls.");
	assertNoServerCaPem(opts.tls, "tls.");
	assertKnownKeys(
		opts.tls,
		[...PORTABLE_TLS_KEYS, "caPem", "serverName"],
		"tls",
	);
	assertKnownKeys(opts.limits, PORTABLE_LIMITS_KEYS, "limits");
	assertKnownKeys(opts.wasmOptions, WASM_FACADE_OPTION_KEYS, "wasmOptions");
	assertBooleanOption(opts.tls?.allowSelfSigned, "tls.allowSelfSigned");
	assertBooleanOption(opts.debug, "debug");
	assertFunctionOption(opts.onSession, "onSession", true);
	assertFunctionOption(opts.log, "log", false);
	assertBooleanOption(
		opts.wasmOptions?.strictW3CErrors,
		"wasmOptions.strictW3CErrors",
	);
	// Generating a certificate and supplying one are opposite requests; neither
	// backend picks one silently.
	if (
		opts.tls?.allowSelfSigned === true &&
		(hasPemText(opts.tls.certPem) || hasPemText(opts.tls.keyPem))
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			"E_INVALID_ARGUMENT: portable createServer: tls.allowSelfSigned cannot be combined with tls.certPem/tls.keyPem",
		);
	}
	if (
		opts.backend !== undefined &&
		opts.backend !== "native" &&
		opts.backend !== "wasm"
	) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: backend must be "native" or "wasm", got ${JSON.stringify(opts.backend)}`,
		);
	}
	const backend = opts.backend ?? selectBackend();
	// One default for both backends; the root native createServer keeps 0.0.0.0.
	const resolved = { ...opts, host: opts.host ?? "127.0.0.1" };
	if (backend === "wasm") {
		return createWasmPortableServer(resolved);
	}
	// Dynamic so the native adapter's `node:stream` import never reaches an IWA.
	const { createNativePortableServer } = await import(
		"./portable/portable-native.js"
	);
	return createNativePortableServer(resolved);
}

function hasPemText(value: string | Uint8Array | undefined): boolean {
	if (value == null) return false;
	return typeof value === "string"
		? value.trim().length > 0
		: value.byteLength > 0;
}

async function createWasmPortableServer(
	opts: PortableCreateServerOptions,
): Promise<PortableServer> {
	const [
		{ createServer: createWasmServer },
		{ validateW3CWrapOptions },
		{ toWasmServerSession },
	] = await Promise.all([
		import("./wasm/server/wasm-create-server.js"),
		import("./shared/options/w3c-client-options.js"),
		import("./wasm/server/wasm-server-session.js"),
	]);
	const { wasmOptions } = opts;
	// Fail at startup, not on the first stream a session opens.
	validateW3CWrapOptions(wasmOptions);
	const server = await createWasmServer({
		host: opts.host,
		port: opts.port,
		tls: {
			certPem: opts.tls.certPem,
			keyPem: opts.tls.keyPem,
			allowSelfSigned: opts.tls.allowSelfSigned,
		},
		limits: opts.limits,
		log: opts.log && ((event) => opts.log?.(wasmLogEventToPortable(event))),
		debug: opts.debug,
		...(opts.wasmModule ? { wasm: opts.wasmModule as WasmModule } : {}),
		...(opts.wasmBind ? { bind: opts.wasmBind } : {}),
		// WasmServerSession already implements the portable surface. Its W3C
		// view is built lazily, so re-wrapping the session with the caller's
		// facade options leaves nothing behind on the discarded wrapper.
		onSession: (session) =>
			opts.onSession(
				wasmOptions
					? toWasmServerSession(session.unwrap(), wasmOptions)
					: session,
			),
	});

	return {
		backend: "wasm",
		address: server.address,
		certHashBase64: server.certHashBase64,
		close: () => server.close(),
	};
}
