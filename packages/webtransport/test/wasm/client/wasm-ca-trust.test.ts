import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { E_TLS } from "../../../src/shared/errors.js";
import {
	connectWasm,
	createUnifiedClient,
	normalizeWasmEndpointOptions,
} from "../../../src/wasm/api.js";
import {
	wasmCaFingerprint,
	wasmPoolKey,
} from "../../../src/wasm/client/wasm-endpoint-pool.js";
import {
	WasmEndpoint,
	type WasmSessionEvents,
} from "../../../src/wasm/endpoint/endpoint.js";
import { createServer as createWasmServer } from "../../../src/wasm/server/wasm-create-server.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";
import { generateTestCaChain } from "../../helpers/wasm-test-ca.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const wasmTestFfi = wasm as unknown as {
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
		expect(endpoint).toBeInstanceOf(WasmEndpoint);
		endpoint.close();
	});

	test("both anchors of a bundle validate their own issuing chains", async () => {
		const first = generateTestCaChain(wasm, "localhost");
		const second = generateTestCaChain(wasm, "localhost");
		expect(first.caPem).not.toBe(second.caPem);
		const bundle = `${first.caPem}\n${second.caPem}`;
		for (const chain of [first, second]) {
			const pair = caTrustedPair(chain, bundle);
			try {
				expect(await until(pair.established)).toBe(true);
			} finally {
				pair.client.close();
				pair.server.close();
			}
		}
	});

	test("distinct CA fixtures produce distinct pooled trust identities", async () => {
		const first = generateTestCaChain(wasm, "localhost");
		const second = generateTestCaChain(wasm, "other.example");
		expect(await wasmCaFingerprint(first.caPem), "SHA-256 of first CA").toBe(
			createHash("sha256").update(first.caPem).digest("hex"),
		);
		expect(await wasmCaFingerprint(second.caPem), "SHA-256 of second CA").toBe(
			createHash("sha256").update(second.caPem).digest("hex"),
		);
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
		const chain = generateTestCaChain(wasm, "localhost");
		const echo: number[] = [];
		let echoedBytes = 0;
		let serverRef: WasmEndpoint | null = null;
		let clientRef: WasmEndpoint | null = null;
		const pair = caTrustedPair(
			chain,
			chain.caPem,
			{
				// A peer stream opens paused until the host takes it.
				onStreamOpened: (_conn, _session, stream) =>
					serverRef?.streamResume(stream),
				onStreamData: (_conn, stream, data, _fin, token) => {
					try {
						if (data.length > 0 && serverRef)
							echoedBytes += serverRef.streamWrite(stream, data);
					} finally {
						if (token) serverRef?.releaseHostReservation(token);
					}
				},
			},
			{
				onStreamOpened: (_conn, _session, stream) =>
					clientRef?.streamResume(stream),
				onStreamData: (_conn, _stream, data, _fin, token) => {
					try {
						echo.push(...data);
					} finally {
						if (token) clientRef?.releaseHostReservation(token);
					}
				},
			},
		);
		serverRef = pair.server;
		clientRef = pair.client;

		try {
			expect(await until(pair.established)).toBe(true);
			const stream = pair.client.openStream(pair.conn, 0n, true);
			expect(stream).toBeGreaterThan(0);
			const bytes = new TextEncoder().encode("ca-verified");
			expect(
				pair.client.streamWrite(stream, bytes.slice()),
				"client write reports full challenge",
			).toBe(bytes.length);
			expect(await until(() => echo.length >= bytes.length)).toBe(true);
			expect(echo).toEqual(Array.from(bytes));
			expect(echoedBytes, "server write reports full echo").toBe(bytes.length);
			expect(
				JSON.parse(pair.server.governorSnapshot()),
				"server releases every CA stream token",
			).toMatchObject({ hostTokensActive: 0, queuedBytesGlobal: 0 });
			expect(
				JSON.parse(pair.client.governorSnapshot()),
				"client releases every CA stream token",
			).toMatchObject({ hostTokensActive: 0, queuedBytesGlobal: 0 });
		} finally {
			pair.client.close();
			pair.server.close();
		}
	});

	test("a client trusting a different CA fails the handshake with E_TLS", async () => {
		const chain = generateTestCaChain(wasm, "localhost");
		const foreign = generateTestCaChain(wasm, "other.example");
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
		const chain = generateTestCaChain(wasm, "localhost");
		const foreign = generateTestCaChain(wasm, "other.example");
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
			await withTimeout(trusted.manager.close(), 5000, "trusted client close");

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
		let failure: unknown;
		try {
			WasmEndpoint.createCaVerifiedClient(
				wasm,
				relay.a,
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				"",
			);
		} catch (error) {
			failure = error;
		}
		expect(failure).toMatchObject({ code: E_TLS });
	});
});
