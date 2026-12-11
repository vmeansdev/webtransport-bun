/**
 * A write that is waiting on flow control when its session ends rejects with
 * E_SESSION_CLOSED, on every client × server pair, bidi and uni, client-side
 * and server-side writers, W3C writers and native Node streams alike, for each
 * way a session ends. A later write fails the same way, and no raw internal
 * code (WT_SESSION_GONE, 386759528) leaks into a message or streamErrorCode.
 * Until 1.0.0 a native writer reported E_STREAM_RESET here, or E_STOP_SENDING
 * with code 386759528 against a wasm peer.
 */
import { describe, expect, test } from "bun:test";
import {
	block,
	type ClientApi,
	type Engine,
	type Ending,
	type Loose,
	openClient,
	openWriters,
	settle,
	startServer,
	WAIT_MS,
} from "../helpers/session-end-writers.js";
import { withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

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

type Case = {
	server: Engine;
	client: Engine;
	api: ClientApi;
	ending: Ending;
	portable?: boolean;
};
const cases: Case[] = [];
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

describe.skipIf(!wasmAvailable)(
	"a write blocked on flow control when its session ends",
	() => {
		for (const c of cases) {
			const server = c.portable ? `/portable ${c.server}` : c.server;
			test(`${c.client} ${c.api} client → ${server} server, ${c.ending}`, async () => {
				const cleanups: (() => unknown)[] = [];
				const vanish = c.ending === "peer vanishes";
				try {
					const server = await startServer(
						c.server,
						cleanups,
						vanish,
						c.portable,
					);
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
					const outcomes = await Promise.all(
						blocked.map((p) => settle(p, waitMs)),
					);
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
			}, 30_000);
		}
	},
);
