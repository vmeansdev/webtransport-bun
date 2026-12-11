/**
 * Cases and the test body of the blocked-write-at-session-end suite
 * (test/cross-engine/blocked-write-session-end-{native,wasm}-server.test.ts),
 * one file per server engine so the two halves run in parallel.
 */
import { expect } from "bun:test";
import { withTimeout } from "./harness.js";
import {
	block,
	type ClientApi,
	type Ending,
	type Engine,
	type Loose,
	openClient,
	openWriters,
	settle,
	startServer,
	WAIT_MS,
} from "./session-end-writers.js";

const SESSION_GONE = "386759528";

function expectSessionClosed(what: string, err: Loose) {
	const seen = {
		what,
		settled: err?.resolved ? "resolved" : err?.pending ? "pending" : "rejected",
		code: err?.code,
		source: err?.source,
		sec: err?.streamErrorCode,
		msg: String(err?.message),
	};
	expect(seen).toMatchObject({
		what,
		settled: "rejected",
		code: "E_SESSION_CLOSED",
		source: "session",
		sec: null,
	});
	expect(seen.msg).not.toContain(SESSION_GONE);
}

const ENGINES: Engine[] = ["native", "wasm"];
const ENDINGS: Ending[] = [
	"client close",
	"session close",
	"server close",
	"peer vanishes",
];

export type Case = {
	server: Engine;
	client: Engine;
	api: ClientApi;
	ending: Ending;
	portable?: boolean;
};
export const cases: Case[] = [];
for (const server of ENGINES)
	for (const client of ENGINES)
		for (const api of client === "native"
			? (["w3c", "node"] as const)
			: (["w3c"] as const))
			for (const ending of ENDINGS) {
				// Only a wasm peer can vanish without a close: its socket is ours.
				if (
					ending === "peer vanishes" &&
					server === "native" &&
					client === "native"
				)
					continue;
				cases.push({ server, client, api, ending });
			}
// The /portable server's sessions are W3C sessions over either backend.
for (const server of ENGINES)
	for (const client of ENGINES)
		for (const ending of ENDINGS.filter((e) => e !== "peer vanishes"))
			cases.push({ server, client, api: "w3c", ending, portable: true });

/** The test name of one case. */
export function caseName(c: Case): string {
	const server = c.portable ? `/portable ${c.server}` : c.server;
	return `${c.client} ${c.api} client → ${server} server, ${c.ending}`;
}

export async function runCase(c: Case): Promise<void> {
	const cleanups: (() => unknown)[] = [];
	const vanish = c.ending === "peer vanishes";
	try {
		const server = await startServer(c.server, cleanups, vanish, c.portable);
		const client = await openClient(
			c.client,
			c.api,
			server.port,
			cleanups,
			vanish,
		);
		await withTimeout(
			(async () => {
				while (server.sessions.length < 1) await Bun.sleep(5);
			})(),
			WAIT_MS,
			"server session",
		);
		const session = server.sessions[0];
		// A vanished peer cannot report; only the surviving side's writers count.
		const watchClient = !vanish || c.server === "wasm";
		const watchServer = !vanish || c.client === "wasm";
		const { writers: all, accepted } = await openWriters(
			client.wt,
			c.api,
			session,
		);
		const writers = all.filter((w) =>
			w.name.startsWith("client") ? watchClient : watchServer,
		);
		const blocked = (await Promise.all(writers.map(block))).map(
			(b) => b.pending,
		);

		if (c.ending === "client close") client.close();
		else if (c.ending === "session close")
			session.close({ code: 7, reason: "bye" });
		else if (c.ending === "server close")
			void Promise.resolve(server.srv.close()).catch(() => {});
		else if (c.server === "wasm") server.vanish();
		else client.vanish();

		const waitMs = vanish ? 10_000 : WAIT_MS;
		const outcomes = await Promise.all(blocked.map((p) => settle(p, waitMs)));
		expect(accepted).toHaveLength(4);
		for (const [i, w] of writers.entries()) {
			expectSessionClosed(`${w.name}: blocked write`, outcomes[i]);
			if (w.closed)
				expectSessionClosed(
					`${w.name}: closed`,
					await settle(w.closed, WAIT_MS),
				);
			const later = w.write(Uint8Array.of(9));
			later.catch(() => {});
			expectSessionClosed(
				`${w.name}: later write`,
				await settle(later, WAIT_MS),
			);
		}
	} finally {
		for (const fn of cleanups.reverse()) {
			try {
				await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
			} catch {}
		}
	}
}
