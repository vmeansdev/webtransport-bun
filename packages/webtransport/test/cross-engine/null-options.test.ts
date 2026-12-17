/**
 * `null` is never "omitted": every option key of every entry point on both
 * engines and `/portable` refuses it with `E_INVALID_ARGUMENT` naming the key,
 * before anything is bound or dialed. Only `undefined` or a missing key means
 * "use the default". The W3C constructors keep their own rules and are not
 * swept here.
 *
 * The key lists come from the code (or from `optionKeys<T>()`, which tsc
 * checks against the option type), so a new option is swept without editing
 * this file.
 */

import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import {
	connectWasm,
	connectWasmUnified,
	createUnifiedClient,
	createWasmServer,
	normalizeWasmEndpointOptions,
	serveOverUdp,
	type WasmClientArgs,
} from "../../src/wasm/api.js";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	exportTicketVault,
	importTicketVault,
	WebTransportError,
	type WebTransportServer,
} from "../../src/index.js";
import { optionKeys } from "../../src/shared/options/options.js";
import { SERVER_CERTIFICATE_HASH_KEYS } from "../../src/shared/options/server-certificate-hashes.js";
import {
	CERT_UPDATE_KEYS,
	CLIENT_OPTION_KEYS,
	CLIENT_TLS_OPTION_KEYS,
	EGRESS_PACER_OPTION_KEYS,
	LIMITS_OPTION_KEYS,
	RATE_LIMIT_OPTION_KEYS,
	REUSE_PORT_STEERING_OPTION_KEYS,
	SERVER_OPTION_KEYS,
	SERVER_TLS_OPTION_KEYS,
	SERVER_TLS_UPDATE_KEYS,
	SNI_ENTRY_KEYS,
} from "../../src/native/options/option-keys.js";
import type { QuicLbOptions } from "../../src/native/options/quic-lb.js";
import {
	WASM_ENDPOINT_OPTION_KEYS,
	WASM_LIMITS_OPTION_KEYS,
	WASM_RATE_LIMIT_OPTION_KEYS,
} from "../../src/wasm/options-defaults.js";
import { WASM_CONNECT_OPTION_KEYS } from "../../src/wasm/client/connect-options.js";
import {
	SERVER_ONLY_REFUSED_KEYS,
	WASM_CERT_UPDATE_KEYS,
	WASM_CREATE_SERVER_OPTION_KEYS,
	WASM_CREATE_SERVER_TLS_KEYS,
	WASM_SNI_ENTRY_KEYS,
	WASM_TLS_UPDATE_KEYS,
} from "../../src/wasm/server/create-server-options.js";
import { createServer as createPortableServer } from "../../src/portable.js";
import type { PortableCreateServerOptions } from "../../src/portable/portable-types.js";
import {
	createServer as createWasmPlugServer,
	createIwaServer,
} from "../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { generateLocalhostCert } from "../helpers/certs.js";
import { withTimeout } from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the test certificate");
afterAll(() => cert.cleanup());
const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
const sniEntry = { serverName: "a.example", ...tls };

// Every wasm case below is refused before the module is touched.
const noWasm = {} as WasmModule;
const relay = new InMemoryRelay();
type Options = Record<string, unknown>;

/** `tls.sni[0].certPem` → `["tls", "sni", 0, "certPem"]`. */
function segments(path: string): Array<string | number> {
	return path
		.split(".")
		.flatMap((part) => {
			const [, key, index] = /^([^[]+)(?:\[(\d+)\])?$/.exec(part) ?? [];
			return index === undefined ? [key] : [key, Number(index)];
		})
		.filter((s): s is string | number => s !== undefined);
}

function setAt(base: unknown, path: Array<string | number>, value: unknown) {
	const [head, ...rest] = path;
	if (head === undefined) return value;
	const copy = (
		Array.isArray(base) ? [...base] : { ...(base as Options) }
	) as Record<string | number, unknown>;
	copy[head] = setAt(copy[head] ?? {}, rest, value);
	return copy;
}

/** One entry point: how to call it, and the containers it takes keys in. */
type Sweep = {
	name: string;
	synchronous?: boolean;
	call: (opts: Options) => unknown;
	/** `[container path ("" for the top level), its keys, the base options]`. */
	containers: Array<[string, readonly string[], Options]>;
	/** Paths whose `null` another rule answers, with why. */
	skip?: Record<string, string>;
};

async function closeIfServer(result: unknown): Promise<void> {
	const close = (result as { close?: () => unknown } | null)?.close;
	if (typeof close === "function") {
		await withTimeout(
			Promise.resolve(close.call(result)),
			5000,
			"close an accepted server",
		);
	}
}

async function refusal(
	call: () => unknown,
	synchronous = false,
): Promise<unknown> {
	let result: unknown;
	try {
		result = call();
	} catch (e) {
		if (!synchronous)
			throw new Error("expected asynchronous rejection", { cause: e });
		return e;
	}
	if (result instanceof Promise) {
		try {
			result = await withTimeout(result, 5000, "option rejection");
		} catch (e) {
			if (synchronous)
				throw new Error("native construction must throw synchronously", {
					cause: e,
				});
			return e;
		}
	}
	await closeIfServer(result);
	throw new Error("accepted null option");
}

function register(sweep: Sweep): void {
	describe(sweep.name, () => {
		for (const [container, keys, base] of sweep.containers) {
			for (const key of keys) {
				const path = container === "" ? key : `${container}.${key}`;
				if (sweep.skip?.[path] !== undefined) continue;
				test(`refuses ${path}: null`, async () => {
					const opts = setAt(base, segments(path), null) as Options;
					const error = await refusal(
						() => sweep.call(opts),
						sweep.synchronous,
					);
					expect(error).toBeInstanceOf(WebTransportError);
					const { code, message } = error as WebTransportError;
					expect(
						{ code, message },
						"null option must name exactly the offending key",
					).toEqual({
						code: E_INVALID_ARGUMENT,
						message: `E_INVALID_ARGUMENT: ${path} must not be null`,
					});
				});
			}
		}
	});
}

const nativeServerBase: Options = {
	port: 0,
	host: "127.0.0.1",
	tls,
	onSession: () => {},
};
const QUIC_LB_KEYS = optionKeys<QuicLbOptions>()([
	"serverId",
	"nonceLen",
	"configRotation",
]);
const quicLb = { serverId: [7], nonceLen: 8 };

register({
	name: "native createServer",
	synchronous: true,
	call: (opts) => createServer(opts as never),
	containers: [
		["", SERVER_OPTION_KEYS, nativeServerBase],
		["tls", SERVER_TLS_OPTION_KEYS, nativeServerBase],
		[
			"tls.sni[0]",
			SNI_ENTRY_KEYS,
			{ ...nativeServerBase, tls: { ...tls, sni: [sniEntry] } },
		],
		["limits", LIMITS_OPTION_KEYS, nativeServerBase],
		["rateLimits", RATE_LIMIT_OPTION_KEYS, nativeServerBase],
		[
			"egressPacer",
			EGRESS_PACER_OPTION_KEYS,
			{ ...nativeServerBase, egressPacer: { pps: 1000 } },
		],
		["quicLb", QUIC_LB_KEYS, { ...nativeServerBase, quicLb }],
		[
			"reusePortSteering",
			REUSE_PORT_STEERING_OPTION_KEYS,
			{
				...nativeServerBase,
				port: 4999,
				reusePort: true,
				quicLb,
				reusePortSteering: { sockArrayPinPath: "/sys/fs/bpf/x", key: 0 },
			},
		],
	],
});

const nativeClientBase: Options = { limits: { handshakeTimeoutMs: 300 } };
const pinned: Options = {
	serverCertificateHashes: [
		{ algorithm: "sha-256", value: new Uint8Array(32) },
	],
};
const nativeClientContainers: Sweep["containers"] = [
	["", CLIENT_OPTION_KEYS, nativeClientBase],
	["tls", CLIENT_TLS_OPTION_KEYS, nativeClientBase],
	["limits", LIMITS_OPTION_KEYS, nativeClientBase],
	["serverCertificateHashes[0]", SERVER_CERTIFICATE_HASH_KEYS, pinned],
];
register({
	name: "native connect",
	call: (opts) => connect("https://127.0.0.1:1", opts as never),
	containers: nativeClientContainers,
});
register({
	name: "native exportTicketVault",
	synchronous: true,
	call: (opts) => exportTicketVault(opts as never),
	containers: nativeClientContainers,
});
register({
	name: "native importTicketVault",
	synchronous: true,
	call: (opts) => importTicketVault("token", opts as never),
	containers: nativeClientContainers,
});

type TlsUpdatable = Pick<
	WebTransportServer,
	| "updateTls"
	| "updateCert"
	| "upsertSniCert"
	| "replaceSniCerts"
	| "removeSniCert"
	| "setUnknownSniPolicy"
>;

function registerTlsUpdates(
	server: () => TlsUpdatable,
	keys: {
		update: readonly string[];
		cert: readonly string[];
		sni: readonly string[];
	},
): void {
	const live = (call: (s: TlsUpdatable, opts: Options) => unknown) => {
		return (opts: Options) => call(server(), opts);
	};
	register({
		name: "updateTls",
		call: live((s, opts) => s.updateTls(opts as never)),
		containers: [
			["", keys.update, {}],
			["sni[0]", keys.sni, { sni: [sniEntry] }],
			["sniUpsert[0]", keys.sni, { sniUpsert: [sniEntry] }],
		],
	});
	register({
		name: "updateCert",
		call: live((s, opts) => s.updateCert(opts as never)),
		containers: [["", keys.cert, tls]],
	});
	register({
		name: "upsertSniCert",
		call: live((s, opts) => s.upsertSniCert(opts as never)),
		containers: [["", keys.sni, sniEntry]],
	});
	register({
		name: "replaceSniCerts",
		call: live((s, opts) => s.replaceSniCerts(opts.sni as never)),
		containers: [["sni[0]", keys.sni, { sni: [sniEntry] }]],
	});
	// The methods' own arguments and list entries follow the same rule.
	describe("null arguments and list entries", () => {
		const cases: Array<[string, (s: TlsUpdatable) => unknown]> = [
			["tls", (s) => s.updateTls(null as never)],
			["tls", (s) => s.updateCert(null as never)],
			["entry", (s) => s.upsertSniCert(null as never)],
			["sni", (s) => s.replaceSniCerts(null as never)],
			["sni[0]", (s) => s.replaceSniCerts([null] as never)],
			["sni[0]", (s) => s.updateTls({ sni: [null] } as never)],
			["sniUpsert[0]", (s) => s.updateTls({ sniUpsert: [null] } as never)],
			["sniRemove[0]", (s) => s.updateTls({ sniRemove: [null] } as never)],
			["serverName", (s) => s.removeSniCert(null as never)],
			["unknownSniPolicy", (s) => s.setUnknownSniPolicy(null as never)],
		];
		for (const [path, call] of cases) {
			test(`refuses ${call.toString().replace(/\s+/g, " ")}`, async () => {
				const error = await refusal(() => call(server()));
				expect(error, "TLS null rejection must be typed").toBeInstanceOf(
					WebTransportError,
				);
				const { code, message } = error as WebTransportError;
				expect({ code, message }).toEqual({
					code: E_INVALID_ARGUMENT,
					message: `E_INVALID_ARGUMENT: ${path} must not be null`,
				});
			});
		}
	});
}

describe("native server TLS updates", () => {
	let server: WebTransportServer;
	beforeAll(() => {
		server = createServer(nativeServerBase as never);
	});
	afterAll(() => server.close());
	registerTlsUpdates(() => server, {
		update: SERVER_TLS_UPDATE_KEYS,
		cert: CERT_UPDATE_KEYS,
		sni: SNI_ENTRY_KEYS,
	});
});

describe.skipIf(!wasmAvailable)("wasm server TLS updates", () => {
	let server: TlsUpdatable & { close(): Promise<void> };
	beforeAll(async () => {
		const wasm = await loadWasmModule();
		const local = new InMemoryRelay();
		server = await createWasmPlugServer({
			host: "127.0.0.1",
			port: 4473,
			tls: { allowSelfSigned: true },
			wasm,
			bind: async () => local.endpoint({ address: "127.0.0.1", port: 4473 }),
			onSession: () => {},
		});
	});
	afterAll(() => server.close());
	registerTlsUpdates(() => server, {
		update: [...WASM_TLS_UPDATE_KEYS, ...SERVER_ONLY_REFUSED_KEYS],
		cert: WASM_CERT_UPDATE_KEYS,
		sni: WASM_SNI_ENTRY_KEYS,
	});
});

const wasmEndpointContainers = (base: Options): Sweep["containers"] => [
	["limits", WASM_LIMITS_OPTION_KEYS, base],
	["rateLimits", WASM_RATE_LIMIT_OPTION_KEYS, base],
];

register({
	name: "normalizeWasmEndpointOptions",
	synchronous: true,
	call: (opts) => normalizeWasmEndpointOptions(opts as never),
	containers: [
		["", WASM_ENDPOINT_OPTION_KEYS, {}],
		...wasmEndpointContainers({}),
	],
});
register({
	name: "createWasmServer",
	synchronous: true,
	call: (opts) =>
		createWasmServer(
			noWasm,
			relay.a,
			() => {},
			undefined,
			undefined,
			opts as never,
		),
	containers: [
		["", WASM_ENDPOINT_OPTION_KEYS, {}],
		...wasmEndpointContainers({}),
	],
});

const SERVE_OVER_UDP_KEYS = optionKeys<Parameters<typeof serveOverUdp>[2]>()([
	"localAddress",
	"localPort",
	"commonName",
	"validityDays",
	"certPem",
	"keyPem",
	"onSession",
	...WASM_ENDPOINT_OPTION_KEYS,
]);
const serveBase: Options = { localPort: 4433, onSession: () => {} };
register({
	name: "serveOverUdp",
	call: (opts) => serveOverUdp(noWasm, async () => relay.a, opts as never),
	containers: [
		["", SERVE_OVER_UDP_KEYS, serveBase],
		...wasmEndpointContainers(serveBase),
	],
});

const wasmServerBase: Options = {
	port: 4433,
	tls: { allowSelfSigned: true },
	wasm: noWasm,
	bind: async () => relay.a,
	onSession: () => {},
};
for (const [name, create] of [
	["wasm createServer", createWasmPlugServer],
	["createIwaServer", createIwaServer],
] as const)
	register({
		name,
		call: (opts) => create(opts as never),
		containers: [
			["", WASM_CREATE_SERVER_OPTION_KEYS, wasmServerBase],
			[
				"tls",
				[...WASM_CREATE_SERVER_TLS_KEYS, ...SERVER_ONLY_REFUSED_KEYS],
				wasmServerBase,
			],
			[
				"tls.sni[0]",
				WASM_SNI_ENTRY_KEYS,
				{ ...wasmServerBase, tls: { ...tls, sni: [sniEntry] } },
			],
			...wasmEndpointContainers(wasmServerBase),
		],
	});

for (const [name, connectClient] of [
	["connectWasm", connectWasm],
	["connectWasmUnified", connectWasmUnified],
] as const)
	register({
		name,
		call: (opts) =>
			connectClient(
				noWasm,
				relay.a,
				"localhost",
				undefined,
				undefined,
				opts as never,
			),
		containers: [
			["", WASM_CONNECT_OPTION_KEYS, {}],
			["limits", WASM_LIMITS_OPTION_KEYS, {}],
			["serverCertificateHashes[0]", SERVER_CERTIFICATE_HASH_KEYS, pinned],
		],
	});

const unified = {
	kind: "wasm",
	wasm: noWasm,
	udp: relay.a,
	authority: "localhost",
};
const UNIFIED_WASM_KEYS = optionKeys<WasmClientArgs>()([
	"kind",
	"wasm",
	"udp",
	"authority",
	"addr",
	"peerAddr",
	...WASM_CONNECT_OPTION_KEYS,
]);
register({
	name: "createUnifiedClient",
	call: (opts) => createUnifiedClient(opts as never),
	containers: [
		["", UNIFIED_WASM_KEYS, unified],
		["limits", WASM_LIMITS_OPTION_KEYS, unified],
		[
			"serverCertificateHashes[0]",
			SERVER_CERTIFICATE_HASH_KEYS,
			{ ...unified, ...pinned },
		],
	],
});

register({
	name: "createUnifiedClient native",
	call: (opts) => createUnifiedClient(opts as never),
	containers: [
		[
			"",
			["kind", "create"],
			{
				kind: "native",
				create: () => {
					throw new Error("unexpected create");
				},
			},
		],
	],
});
const PORTABLE_KEYS = optionKeys<PortableCreateServerOptions>()([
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
const PORTABLE_TLS_KEYS = optionKeys<PortableCreateServerOptions["tls"]>()([
	"certPem",
	"keyPem",
	"allowSelfSigned",
]);
const PORTABLE_LIMIT_KEYS = optionKeys<
	NonNullable<PortableCreateServerOptions["limits"]>
>()([
	"maxStreamsPerSessionBidi",
	"maxStreamsGlobal",
	"backpressureTimeoutMs",
	"streamIdleWarningMs",
]);
const PORTABLE_WASM_OPTION_KEYS = optionKeys<
	NonNullable<PortableCreateServerOptions["wasmOptions"]>
>()(["strictW3CErrors", "datagramsReadableType"]);
for (const backend of ["native", "wasm"] as const) {
	const base: Options = {
		backend,
		port: 0,
		host: "127.0.0.1",
		tls,
		onSession: () => {},
		wasmModule: noWasm,
		wasmBind: async () => relay.a,
	};
	register({
		name: `portable createServer (${backend})`,
		call: (opts) => createPortableServer(opts as never),
		containers: [
			["", PORTABLE_KEYS, base],
			["tls", [...PORTABLE_TLS_KEYS, "caPem", "serverName"], base],
			["limits", PORTABLE_LIMIT_KEYS, base],
			["wasmOptions", PORTABLE_WASM_OPTION_KEYS, base],
		],
	});
}
