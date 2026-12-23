/**
 * The promise-free datagram send must exist on the *client* session handle too.
 *
 * `NativeClientSession.sendDatagram` already asks for it — index.ts calls
 * `sendDatagramWithoutPromise(...)` before falling back — but the native
 * `ClientSessionHandle` implemented no `trySendDatagram`, so the guard at
 * `typeof trySend !== "function"` made that branch dead code on every client
 * send and every client datagram kept paying an N-API promise. The field is
 * declared optional on `NativeSessionHandle`, which is why the type checker
 * never noticed.
 *
 * That promise is the exposure this whole close-contract line of work exists to
 * remove: each one is a ThreadsafeFunction, and a live TSFN is a reference on
 * the host event loop that the addon can neither observe nor release.
 */

import { describe, expect, it } from "bun:test";
import { connect, createServer } from "../../../src/index.js";
import { __TESTING__ } from "../../../src/internal.js";
import { sendNativeDatagram } from "../../../src/native/session/session-common.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { forEachWithTimeout } from "../../helpers/harness.js";

const addon = __TESTING__.nativeAddonForTests;

describe("client promise-free datagram send", () => {
	it("is implemented on the native client session handle", () => {
		expect(addon).toBeDefined();
		// The falsifier: undefined on the shipped addon, so every client send
		// fell through to the parking path.
		expect(typeof addon?.ClientSessionHandle?.prototype?.trySendDatagram).toBe(
			"function",
		);
		// Both handles must offer it, or "promise-free on both handles" is only
		// half true.
		expect(typeof addon?.SessionHandle?.prototype?.trySendDatagram).toBe(
			"function",
		);
	});

	it("delivers a majority of loopback datagrams", async () => {
		const cert = generateCertForNames(["localhost", "127.0.0.1"]);
		expect(cert).not.toBeNull();

		const COUNT = 64;
		expect(COUNT, "must exercise 64 datagrams").toBe(64);
		const received = new Set<number>();
		let invalid = 0;
		let resolveDone: () => void;
		const done = new Promise<void>((r) => {
			resolveDone = r;
		});
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: async (session) => {
				await forEachWithTimeout(
					session.incomingDatagrams(),
					60_000,
					"client-sync-datagram server receive",
					async (payload) => {
						const id = payload[0];
						if (payload.length !== 1 || id === undefined || id >= COUNT)
							invalid++;
						else received.add(id);
						if (received.size === COUNT) resolveDone();
					},
				);
			},
		});

		try {
			const client = await connect(
				`https://127.0.0.1:${server.address.port}/dgram`,
				{ tls: { insecureSkipVerify: true } },
			);
			for (let i = 0; i < COUNT; i += 1) {
				await client.sendDatagram(new Uint8Array([i & 0xff]));
			}
			await Promise.race([done, new Promise((r) => setTimeout(r, 5000))]);
			// Delivery permits loss. The separate handle test verifies routing.
			expect(invalid).toBe(0);
			expect(received.size).toBeGreaterThan(COUNT / 2);
			await client.close();
		} finally {
			await server.close();
			cert.cleanup();
		}
	}, 30_000);
});

it("takes the sync path on success and parks once on would-block", async () => {
	const tested: unknown[] = [];
	for (const status of [undefined, "E_WOULD_BLOCK"]) {
		tested.push(status);
		const calls: string[] = [];
		await sendNativeDatagram(
			{
				trySendDatagram(bytes: Buffer) {
					calls.push(`try ${bytes.toString("hex")}`);
					return status;
				},
				async sendDatagram(bytes: Buffer) {
					calls.push(`park ${bytes.toString("hex")}`);
				},
			} as never,
			false,
			Uint8Array.of(42),
		);
		expect(calls).toEqual(
			process.env.WEBTRANSPORT_DATAGRAM_SEND_SYNC === "0"
				? ["park 2a"]
				: status
					? ["try 2a", "park 2a"]
					: ["try 2a"],
		);
	}
	expect(tested, "both sync outcomes required").toEqual([
		undefined,
		"E_WOULD_BLOCK",
	]);
});
