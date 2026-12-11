import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createUnifiedClient,
	normalizeWasmEndpointOptions,
} from "../../../src/wasm/api.js";
import {
	WasmEndpoint,
	type WasmSessionEvents,
} from "../../../src/wasm/endpoint/endpoint.js";
import { E_TLS } from "../../../src/shared/errors.js";
import { createServer as createWasmServer } from "../../../src/wasm/server/wasm-create-server.js";
import {
	wasmCaFingerprint,
	wasmPoolKey,
} from "../../../src/wasm/client/wasm-endpoint-pool.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

// Test-only FFI: the CA chain generator is compiled in under `dev-insecure`
// only, so it exists in `pkg` builds and never in a shipped artifact.
const wasmTestFfi = wasm as unknown as {
	wt_generate_ca_signed_cert_for_test(
		commonName: string,
		validityDays: number,
		notBeforeUnix: number,
	): string;
	wt_new_server_with_options(configJson: string): string;
};

function notBefore() {
	return Math.floor(Date.now() / 1000) - 3600;
}

function generatedCert(commonName: string) {
	return JSON.parse(wasm.wt_generate_cert(commonName, 14, notBefore())) as {
		certPem: string;
		keyPem: string;
		hashBase64: string;
	};
}

function generatedChain(commonName: string) {
	const parsed = JSON.parse(
		wasmTestFfi.wt_generate_ca_signed_cert_for_test(
			commonName,
			14,
			notBefore(),
		),
	) as {
		caPem?: string;
		certPem?: string;
		keyPem?: string;
		error?: string;
	};
	if (parsed.error) throw new Error(`chain generation failed: ${parsed.error}`);
	return parsed as Required<Omit<typeof parsed, "error">>;
}

/**
 * A server holding `chain`'s CA-issued leaf, and a client that trusts only
 * `clientCaPem`, wired back to back over an in-memory relay.
 */
function caTrustedPair(
	chain: { caPem: string; certPem: string; keyPem: string },
	clientCaPem: string,
	serverEvents: WasmSessionEvents = {},
	clientEvents: WasmSessionEvents = {},
) {
	const relay = new InMemoryRelay();
	const parsed = JSON.parse(
		wasmTestFfi.wt_new_server_with_options(
			JSON.stringify({
				addr: "127.0.0.1:4433",
				peerAddr: "127.0.0.1:5544",
				commonName: "localhost",
				validityDays: 14,
				notBeforeUnix: notBefore(),
				certPem: chain.certPem,
				keyPem: chain.keyPem,
				...normalizeWasmEndpointOptions(),
			}),
		),
	) as { eid?: number; error?: string };
	if (parsed.error || parsed.eid == null) {
		throw new Error(`wt_new_server failed: ${parsed.error ?? "unknown"}`);
	}

	let serverEstablished = false;
	let clientEstablished = false;
	let clientClosed: number | null = null;
	const server = WasmEndpoint.adopt(wasm, relay.a, parsed.eid, {
		...serverEvents,
		onEstablished: () => {
			serverEstablished = true;
		},
	});
	const client = WasmEndpoint.createCaVerifiedClient(
		wasm,
		relay.b,
		"127.0.0.1:5544",
		"127.0.0.1:4433",
		clientCaPem,
		{
			...clientEvents,
			onEstablished: () => {
				clientEstablished = true;
			},
			onClosed: (_conn, code) => {
				clientClosed = code;
			},
		},
	);
	const conn = client.connect("localhost");
	return {
		server,
		client,
		conn,
		established: () => serverEstablished && clientEstablished,
		closed: () => clientClosed,
	};
}

async function until(predicate: () => boolean, timeoutMs = 3000) {
	const deadline = Date.now() + timeoutMs;
	while (!predicate() && Date.now() < deadline) await Bun.sleep(5);
	return predicate();
}

describe.skipIf(!wasmAvailable)("wasm client CA-root trust", () => {
	test("accepts a well-formed CA bundle", () => {
		const relay = new InMemoryRelay();
		const ca = generatedCert("ca.example");
		const endpoint = WasmEndpoint.createCaVerifiedClient(
			wasm,
			relay.a,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			ca.certPem,
		);
		expect(endpoint).toBeDefined();
		endpoint.close();
	});

	test("accepts a multi-anchor bundle", () => {
		const relay = new InMemoryRelay();
		const first = generatedCert("ca1.example");
		const second = generatedCert("ca2.example");
		const endpoint = WasmEndpoint.createCaVerifiedClient(
			wasm,
			relay.a,
			"127.0.0.1:5544",
			"127.0.0.1:4433",
			`${first.certPem}\n${second.certPem}`,
		);
		expect(endpoint).toBeDefined();
		endpoint.close();
	});

	test("distinct CA fixtures produce distinct pooled trust identities", async () => {
		const first = generatedChain("localhost");
		const second = generatedChain("other.example");
		const firstKey = wasmPoolKey({
			scheme: "https",
			host: "localhost",
			port: 443,
			serverName: "localhost",
			tlsFingerprint: `ca:${await wasmCaFingerprint(first.caPem)}`,
		});
		const secondKey = wasmPoolKey({
			scheme: "https",
			host: "localhost",
			port: 443,
			serverName: "localhost",
			tlsFingerprint: `ca:${await wasmCaFingerprint(second.caPem)}`,
		});
		expect(firstKey).not.toBe(secondKey);
	});

	test("rejects malformed roots with E_TLS, matching native", () => {
		const relay = new InMemoryRelay();
		const key = generatedCert("key.example").keyPem;
		for (const bad of [
			"not a pem",
			"-----BEGIN CERTIFICATE-----\nZm9v\n-----END CERTIFICATE-----",
			key,
		]) {
			let thrown: unknown;
			try {
				WasmEndpoint.createCaVerifiedClient(
					wasm,
					relay.a,
					"127.0.0.1:5544",
					"127.0.0.1:4433",
					bad,
				);
			} catch (err) {
				thrown = err;
			}
			expect(thrown).toBeInstanceOf(Error);
			expect((thrown as { code?: string }).code).toBe(E_TLS);
			expect(String(thrown)).toContain("E_TLS");
			// The failure must not be reported as a generic internal error.
			expect(String(thrown)).not.toContain("E_INTERNAL");
		}
	});

	test("connectWasm rejects pinning and CA roots together", async () => {
		const relay = new InMemoryRelay();
		const ca = generatedCert("ca.example");
		await expect(
			connectWasm(
				wasm,
				relay.a,
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				{ certHashBase64: ca.hashBase64, caPem: ca.certPem },
			),
		).rejects.toMatchObject({
			code: "E_INVALID_ARGUMENT",
			message: expect.stringMatching(/E_INVALID_ARGUMENT.*mutually exclusive/),
		});
	});

	test("completes a handshake and echoes over a CA-verified chain", async () => {
		const chain = generatedChain("localhost");
		let echo: Uint8Array | null = null;
		let serverRef: WasmEndpoint | null = null;
		let clientRef: WasmEndpoint | null = null;
		const pair = caTrustedPair(
			chain,
			chain.caPem,
			{
				// A peer stream opens paused until the host takes it.
				onStreamOpened: (_conn, _session, stream) =>
					serverRef?.streamResume(stream),
				onStreamData: (_conn, stream, data) => {
					if (data.length > 0) serverRef?.streamWrite(stream, data);
				},
			},
			{
				onStreamOpened: (_conn, _session, stream) =>
					clientRef?.streamResume(stream),
				onStreamData: (_conn, _stream, data) => {
					if (data.length > 0) echo = data.slice();
				},
			},
		);
		serverRef = pair.server;
		clientRef = pair.client;

		expect(await until(pair.established)).toBe(true);

		const stream = pair.client.openStream(pair.conn, 0n, true);
		expect(stream).toBeGreaterThanOrEqual(0);
		pair.client.streamWrite(stream, new TextEncoder().encode("ca-verified"));
		expect(await until(() => echo !== null)).toBe(true);
		expect(new TextDecoder().decode(echo as unknown as Uint8Array)).toBe(
			"ca-verified",
		);

		pair.client.close();
		pair.server.close();
	});

	test("a client trusting a different CA fails the handshake with E_TLS", async () => {
		const chain = generatedChain("localhost");
		const foreign = generatedChain("other.example");
		const pair = caTrustedPair(chain, foreign.caPem);

		expect(await until(() => pair.closed() !== null)).toBe(true);
		expect(pair.established()).toBe(false);
		// unknown_ca (48): the leaf does not chain to the only trusted anchor.
		expect(pair.client.takeLastError()).toBe(
			"E_TLS: handshake failed with TLS alert 48",
		);

		pair.client.close();
		pair.server.close();
	});

	test("createUnifiedClient hands caPem to the engine", async () => {
		const chain = generatedChain("localhost");
		const foreign = generatedChain("other.example");
		const relay = new InMemoryRelay();
		const serverAddr = { address: "127.0.0.1", port: 4433 };
		const server = await createWasmServer({
			host: serverAddr.address,
			port: serverAddr.port,
			tls: { certPem: chain.certPem, keyPem: chain.keyPem },
			wasm,
			bind: async () => relay.endpoint(serverAddr),
			onSession: () => {},
		});
		const connectTrusting = async (caPem: string, port: number) => {
			const { transport, manager } = await createUnifiedClient({
				kind: "wasm",
				wasm,
				udp: relay.endpoint({ address: "127.0.0.1", port }),
				authority: "localhost",
				addr: `127.0.0.1:${port}`,
				peerAddr: "127.0.0.1:4433",
				caPem,
				limits: { handshakeTimeoutMs: 2000 },
			});
			return { ready: transport.ready, manager };
		};
		try {
			const trusted = await withTimeout(
				connectTrusting(chain.caPem, 5544),
				5000,
				"unified client trusting the issuing CA",
			);
			await withTimeout(trusted.ready, 5000, "CA-verified ready");
			trusted.manager.close();

			await expect(
				withTimeout(
					connectTrusting(foreign.caPem, 5545),
					5000,
					"unified client trusting a foreign CA",
				),
			).rejects.toMatchObject({ code: E_TLS });
		} finally {
			await withTimeout(server.close(), 5000, "wasm server close");
		}
	});

	test("an empty trust configuration is refused wasm-side", () => {
		const relay = new InMemoryRelay();
		expect(() =>
			WasmEndpoint.createCaVerifiedClient(
				wasm,
				relay.a,
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				"",
			),
		).toThrow(/certHashesBase64 missing|E_TLS/);
	});
});
