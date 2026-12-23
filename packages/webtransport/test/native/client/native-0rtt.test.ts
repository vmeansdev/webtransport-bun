/**
 * Native 0-RTT (fork-backed) tests.
 *
 * Isolation note: the native client ticket store is process-global and keyed
 * by rustls ServerName. Every test here connects to 127.0.0.1, so each test
 * uses a UNIQUE `serverName` (SNI) to key its tickets separately and avoid a
 * stale ticket from another test's (now-closed, different-keyed) server being
 * offered and rejected. insecureSkipVerify makes the name irrelevant to cert
 * validation.
 *
 * Determinism note: client-side signals are deterministic — has0Rtt (did we
 * offer a resumption ticket) and accepted0Rtt (did the same-process server
 * accept it). Server-side `is_0rtt` (was the CONNECT read before the
 * handshake completed) is a genuine race on ~0-RTT loopback and is therefore
 * NOT asserted as a fixed value. The replay-safety invariant that IS asserted
 * holds regardless of that race: under the default policy, a session reaches
 * onSession only once handshakeConfirmed is true.
 */

import { describe, expect, it } from "bun:test";
import {
	type ClientOptions,
	connect,
	createServer,
	exportTicketVault,
	importTicketVault,
	type ServerSession,
} from "../../../src/index.js";
import { childResult, runChild } from "../../helpers/child.js";
import { withTimeout } from "../../helpers/harness.js";

// Real 0-RTT handshake + resumption round trips; the 5s default is too tight
// on the slowest shared macOS lane (measured on the former Bun 1.3.9 lane).
// A functional failure still throws well within this bound.
const HANDSHAKE_TEST_TIMEOUT_MS = process.env.CI ? 20_000 : 10_000;

function clientOpts(serverName: string, enable0Rtt = false): ClientOptions {
	return {
		tls: { insecureSkipVerify: true, serverName },
		...(enable0Rtt ? { enable0Rtt: true } : {}),
	};
}

async function connectWithRetry(
	url: string,
	opts: Parameters<typeof connect>[1],
	timeoutMs = 6000,
): Promise<Awaited<ReturnType<typeof connect>>> {
	const deadline = Date.now() + timeoutMs;
	let lastErr: unknown;
	while (Date.now() < deadline) {
		try {
			return await connect(url, opts);
		} catch (err) {
			lastErr = err;
			await Bun.sleep(100);
		}
	}
	throw lastErr ?? new Error("connectWithRetry: timed out");
}

async function waitUntil(
	condition: () => boolean,
	timeoutMs: number,
	intervalMs = 25,
): Promise<boolean> {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (condition()) return true;
		await Bun.sleep(intervalMs);
	}
	return condition();
}

/**
 * Establish a session, hold it briefly so the NewSessionTickets land in the
 * client store, then close it. Leaves a resumable ticket for `serverName`.
 */
async function primeTicket(port: number, serverName: string): Promise<void> {
	const first = await connectWithRetry(
		`https://127.0.0.1:${port}`,
		clientOpts(serverName, true),
	);
	await Bun.sleep(200);
	first.close();
	await withTimeout(first.closed, 3000, "0-RTT session close");
}

describe("native 0-RTT", () => {
	it(
		"sessions report no 0-RTT involvement when the feature is off",
		async () => {
			const serverSessions: ServerSession[] = [];
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: (session) => {
					serverSessions.push(session);
				},
			});
			const port = server.address.port;
			try {
				const client = await connectWithRetry(
					`https://127.0.0.1:${port}`,
					clientOpts("no-0rtt.test"),
				);
				expect(client.has0Rtt).toBe(false);
				expect(client.accepted0Rtt).toBe(false);
				expect(client.handshakeConfirmed).toBe(true);
				expect(await waitUntil(() => serverSessions.length === 1, 3000)).toBe(
					true,
				);
				expect(serverSessions[0]!.has0Rtt).toBe(false);
				expect(serverSessions[0]!.accepted0Rtt).toBe(false);
				expect(serverSessions[0]!.handshakeConfirmed).toBe(true);
				client.close();
			} finally {
				await server.close();
			}
		},
		HANDSHAKE_TEST_TIMEOUT_MS,
	);

	it("refuses allowEarlySession: true without enable0Rtt: true", () => {
		// Only a 0-RTT session can arrive before its handshake is confirmed, so
		// without enable0Rtt the option would be accepted and change nothing.
		for (const enable0Rtt of [undefined, false]) {
			expect(() =>
				createServer({
					port: 0,
					host: "127.0.0.1",
					tls: { certPem: "", keyPem: "" },
					allowEarlySession: true,
					...(enable0Rtt === undefined ? {} : { enable0Rtt }),
					onSession: () => {},
				}),
			).toThrow(
				expect.objectContaining({
					code: "E_INVALID_ARGUMENT",
					message:
						"E_INVALID_ARGUMENT: allowEarlySession requires enable0Rtt: true",
				}),
			);
		}
	});

	it(
		"rejects enable0Rtt combined with allowPooling",
		async () => {
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: () => {},
			});
			const port = server.address.port;
			try {
				await expect(
					connect(`https://127.0.0.1:${port}`, {
						...clientOpts("reject-pool.test", true),
						allowPooling: true,
					}),
				).rejects.toMatchObject({ code: "E_UNSUPPORTED_ARGUMENT" });
			} finally {
				await server.close();
			}
		},
		HANDSHAKE_TEST_TIMEOUT_MS,
	);

	it(
		"resumed reconnect rides 0-RTT: client offers early data and it is accepted",
		async () => {
			const name = "resume.test";
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "" },
				enable0Rtt: true,
				allowEarlySession: true, // observe without the deferral for this test
				onSession: () => {},
			});
			const port = server.address.port;
			try {
				await primeTicket(port, name);

				// Second connect must offer the ticket as early data and have it
				// accepted by the same-process server (deterministic client-side).
				const second = await connect(
					`https://127.0.0.1:${port}`,
					clientOpts(name, true),
				);
				expect(second.has0Rtt).toBe(true);
				expect(await waitUntil(() => second.handshakeConfirmed, 3000)).toBe(
					true,
				);
				expect(second.accepted0Rtt).toBe(true);
				second.close();
				await withTimeout(second.closed, 3000, "0-RTT session close");
			} finally {
				await server.close();
			}
		},
		HANDSHAKE_TEST_TIMEOUT_MS,
	);

	it(
		"a plain (non-resumed) connect never offers early data even with enable0Rtt",
		async () => {
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "" },
				enable0Rtt: true,
				onSession: () => {},
			});
			const port = server.address.port;
			try {
				const first = await connectWithRetry(
					`https://127.0.0.1:${port}`,
					clientOpts("fresh.test", true),
				);
				expect(first.has0Rtt).toBe(false);
				expect(first.handshakeConfirmed).toBe(true);
				first.close();
				await withTimeout(first.closed, 3000, "0-RTT session close");
			} finally {
				await server.close();
			}
		},
		HANDSHAKE_TEST_TIMEOUT_MS,
	);

	it(
		"defers onSession until the handshake is confirmed (default replay-safety policy)",
		async () => {
			const name = "deferred.test";
			const confirmedAtCallback: boolean[] = [];
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "" },
				enable0Rtt: true,
				// allowEarlySession omitted -> deferred default.
				onSession: (session) => {
					confirmedAtCallback.push(session.handshakeConfirmed);
				},
			});
			const port = server.address.port;
			try {
				await primeTicket(port, name);

				const second = await connect(
					`https://127.0.0.1:${port}`,
					clientOpts(name, true),
				);
				expect(second.has0Rtt).toBe(true);
				expect(
					await waitUntil(() => confirmedAtCallback.length === 2, 3000),
				).toBe(true);
				// Invariant: under the default policy a session is never surfaced
				// to onSession before its handshake is confirmed, whether or not the
				// server happened to read the request as 0-RTT. This is the gate
				// that makes the replayable session request safe by default.
				expect(confirmedAtCallback.every((c) => c === true)).toBe(true);
				second.close();
				await withTimeout(second.closed, 3000, "0-RTT session close");
			} finally {
				await server.close();
			}
		},
		HANDSHAKE_TEST_TIMEOUT_MS,
	);

	for (const allowEarlySession of [false, true])
		it(
			`resumed dispatch while handshake replies are held (allowEarlySession=${allowEarlySession})`,
			async () => {
				const name = `early-${allowEarlySession}.test`;
				const confirmations: boolean[] = [];
				const server = createServer({
					port: 0,
					tls: { certPem: "", keyPem: "" },
					enable0Rtt: true,
					allowEarlySession,
					onSession(session) {
						confirmations.push(session.handshakeConfirmed);
					},
				});
				const port = server.address.port;
				let peer = 0;
				let closing = false;
				let hold = false;
				const replies: Buffer[] = [];
				// Hold only the return leg during resumption. The server sees the early request,
				// but the client cannot complete the handshake until replies are released.
				const relay = await Bun.udpSocket({
					hostname: "127.0.0.1",
					port: 0,
					socket: {
						data(socket, data, sourcePort) {
							if (sourcePort === port) {
								if (closing || !peer) return;
								if (hold) {
									if (replies.length < 128) replies.push(Buffer.from(data));
									return;
								}
								socket.send(data, peer, "127.0.0.1");
							} else {
								peer = sourcePort;
								socket.send(data, port, "127.0.0.1");
							}
						},
					},
				});
				try {
					// Prime directly so late replies cannot target a closed UDP peer.
					await primeTicket(port, name);
					hold = true;
					const pending = connect(
						`https://127.0.0.1:${relay.port}`,
						clientOpts(name, true),
					);
					pending.catch(() => {});
					await waitUntil(() => replies.length > 0, 1000);
					const early = await waitUntil(() => confirmations.length === 2, 1500);
					hold = false;
					for (const bytes of replies) relay.send(bytes, peer, "127.0.0.1");
					const second = await pending;
					try {
						expect(second.has0Rtt).toBe(true);
						expect(await waitUntil(() => second.handshakeConfirmed, 3000)).toBe(
							true,
						);
						expect(second.accepted0Rtt).toBe(true);
						expect(replies.length).toBeGreaterThan(0);
						expect(early, "resumed dispatch before peer confirmation").toBe(
							allowEarlySession,
						);
						expect(
							await waitUntil(() => confirmations.length === 2, 3000),
						).toBe(true);
						expect(confirmations).toEqual([true, !allowEarlySession]);
					} finally {
						closing = true;
						second.close();
						await withTimeout(second.closed, 3000, "0-RTT session close");
					}
				} finally {
					relay.close();
					await server.close();
				}
			},
			HANDSHAKE_TEST_TIMEOUT_MS,
		);

	it(
		"vault export/import is an opaque, consume-once, process-local round trip",
		async () => {
			const name = "vault.test";
			const server = createServer({
				port: 0,
				tls: { certPem: "", keyPem: "" },
				enable0Rtt: true,
				onSession: () => {},
			});
			const port = server.address.port;
			try {
				await primeTicket(port, name);

				const identity = clientOpts(name, true);
				const token = exportTicketVault(identity, name);
				expect(token).toBeString();
				// Draining twice yields nothing.
				expect(exportTicketVault(identity, name)).toBeNull();

				// An empty process cannot use this handle. A distinct TLS trust
				// store can hold the tickets, but only the original verifier should
				// be asked to resume. Move them back before the handshake.
				const other: ClientOptions = { tls: { serverName: name } };
				expect(exportTicketVault(other, name)).toBeNull();
				const child = await runChild(
					`
const { importTicketVault } = await import(PUBLIC_MODULE);
report(importTicketVault(process.env.VAULT_TOKEN,{tls:{insecureSkipVerify:true,serverName:"vault.test"}}));
`,
					{ VAULT_TOKEN: token! },
					5000,
				);
				expect(childResult(child), "foreign process cannot import").toBe(false);
				expect(importTicketVault(token!, other)).toBe(true);
				expect(importTicketVault(token!, identity)).toBe(false);
				expect(importTicketVault("wt0rtt-vault-bogus", identity)).toBe(false);
				const moved = exportTicketVault(other, name);
				expect(moved, "tickets moved to distinct trust store").toBeString();
				expect(moved).not.toBe(token);
				expect(exportTicketVault(other, name)).toBeNull();
				expect(exportTicketVault(identity, name)).toBeNull();
				expect(importTicketVault(moved!, identity)).toBe(true);
				expect(importTicketVault(moved!, identity)).toBe(false);
				// The re-imported tickets still resume.
				const resumed = await connect(
					`https://127.0.0.1:${port}`,
					clientOpts(name, true),
				);
				expect(resumed.has0Rtt).toBe(true);
				expect(await waitUntil(() => resumed.handshakeConfirmed, 3000)).toBe(
					true,
				);
				expect(resumed.accepted0Rtt).toBe(true);
				resumed.close();
				await withTimeout(resumed.closed, 3000, "0-RTT session close");
			} finally {
				await server.close();
			}
		},
		HANDSHAKE_TEST_TIMEOUT_MS,
	);
});
