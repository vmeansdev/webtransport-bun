/**
 * `maxSessions: 1` under concurrent connects: the server never holds two
 * sessions, and every refused client's `ready` rejects with
 * E_LIMIT_EXCEEDED. Until 1.0.0 the native server answered a refused CONNECT
 * with 200 and then closed it with 3992, so a client could see `ready` resolve
 * before the close landed (about 6 rounds in 1000 with 6 concurrent clients).
 */

import { afterAll, expect, test } from "bun:test";
import { createServer, WebTransport } from "../../../src/index.js";
import { generateLocalhostCert } from "../../helpers/certs.js";
import { sleep, withTimeout } from "../../helpers/harness.js";

const cert = generateLocalhostCert();
if (!cert) throw new Error("failed to generate the test certificate");
afterAll(() => cert.cleanup());

const ROUNDS = 60;
const CLIENTS = 6;

test("concurrent connects against maxSessions 1 admit exactly one", async () => {
	const outcomes = new Map<string, number>();
	let mostSessions = 0;
	for (let round = 0; round < ROUNDS; round++) {
		const admitted = Promise.withResolvers<void>();
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			limits: { maxSessions: 1 },
			onSession: () => admitted.resolve(),
		});
		const clients = Array.from(
			{ length: CLIENTS },
			() =>
				new WebTransport(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
		);
		try {
			// The CONNECT response can reach the client before the server
			// finishes registration and records the successful handshake.
			const outcomesReady = Promise.all(
				clients.map((client) =>
					client.ready.then(
						() => "ready",
						(error: { code?: string }) => error.code ?? "error",
					),
				),
			);
			const [results] = await withTimeout(
				Promise.all([outcomesReady, admitted.promise]),
				5000,
				"client outcomes and server admission",
			);
			// A second early ready in one round cannot be offset by zero in another.
			const wave = server.metricsSnapshot();
			expect(
				wave.handshakeLatency?.count,
				"successful CONNECTs in this round",
			).toBe(1);
			expect(wave.sessionsActive, "held sessions in this round").toBe(1);
			expect(
				results.filter((result) => result === "ready"),
				"ready clients in this round",
			).toHaveLength(1);
			expect(
				results.filter((result) => result === "E_LIMIT_EXCEEDED"),
				"capacity refusals in this round",
			).toHaveLength(CLIENTS - 1);
			for (const result of results) {
				outcomes.set(result, (outcomes.get(result) ?? 0) + 1);
			}
			mostSessions = Math.max(
				mostSessions,
				server.metricsSnapshot().sessionsActive,
			);
		} finally {
			for (const client of clients) client.close();
			await sleep(1);
			await withTimeout(server.close(), 5000, "server close");
		}
	}
	expect(mostSessions).toBe(1);
	expect(Object.fromEntries(outcomes)).toStrictEqual({
		ready: ROUNDS,
		E_LIMIT_EXCEEDED: ROUNDS * (CLIENTS - 1),
	});
}, 120_000);
