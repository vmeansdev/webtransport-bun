/**
 * Streams the server opened and the application still holds give back their
 * slots when their session ends: server and session `streamsActive` read 0
 * on both server engines, for every client engine and ending (a vanished
 * peer included, which ends the session by its idle timeout), bidi and uni,
 * without garbage collection. Until 1.0.0 a native server kept them counted
 * (and against `maxStreamsGlobal`) until the collector finalised them.
 */
import { describe, expect, test } from "bun:test";
import {
	type Engine,
	type Ending,
	type Loose,
	openClient,
	startServer,
	WAIT_MS,
	writerOf,
} from "../helpers/session-end-writers.js";
import { withTimeout } from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

const ENGINES: Engine[] = ["native", "wasm"];
const ENDINGS: Ending[] = [
	"client close",
	"session close",
	"server close",
	"peer vanishes",
];
const HELD = 3;

function gauges(srv: Loose, session: Loose) {
	return {
		server: srv.metricsSnapshot().streamsActive,
		session: session.metricsSnapshot().streamsActive,
	};
}

describe.skipIf(!wasmAvailable)(
	"held server-created streams at session end",
	() => {
		for (const server of ENGINES)
			for (const client of ENGINES)
				for (const ending of ENDINGS)
					for (const kind of ["bidi", "uni"] as const) {
						// Only a wasm client can vanish without a close: its socket is ours.
						const vanish = ending === "peer vanishes";
						if (vanish && client === "native") continue;
						test(`${client} client → ${server} server, ${kind}, ${ending}`, async () => {
							const cleanups: (() => unknown)[] = [];
							try {
								const rig = await startServer(server, cleanups, vanish);
								const peer = await openClient(
									client,
									"w3c",
									rig.port,
									cleanups,
									vanish,
								);
								await withTimeout(
									(async () => {
										while (rig.sessions.length < 1) await Bun.sleep(5);
									})(),
									WAIT_MS,
									"server session",
								);
								const session = rig.sessions[0];
								const held: Loose[] = [];
								for (let i = 0; i < HELD; i++) {
									const stream =
										kind === "bidi"
											? await session.createBidirectionalStream()
											: await session.createUnidirectionalStream();
									held.push(stream);
									await withTimeout(
										writerOf(`${kind} ${i}`, stream).write(Uint8Array.of(1)),
										WAIT_MS,
										"write",
									);
								}
								expect(gauges(rig.srv, session)).toEqual({
									server: HELD,
									session: HELD,
								});

								if (ending === "client close") peer.close();
								else if (ending === "session close") session.close();
								else if (ending === "server close")
									void Promise.resolve(rig.srv.close()).catch(() => {});
								else peer.vanish();
								await withTimeout(
									session.closed,
									vanish ? 10_000 : WAIT_MS,
									"session.closed",
								);

								const deadline = Date.now() + WAIT_MS;
								let seen = gauges(rig.srv, session);
								while (
									(seen.server !== 0 || seen.session !== 0) &&
									Date.now() < deadline
								) {
									await Bun.sleep(25);
									seen = gauges(rig.srv, session);
								}
								expect(seen).toEqual({ server: 0, session: 0 });
								expect(held).toHaveLength(HELD);
							} finally {
								for (const fn of cleanups.reverse()) {
									try {
										await withTimeout(
											Promise.resolve(fn()),
											WAIT_MS,
											"cleanup",
										);
									} catch {}
								}
							}
						}, 30_000);
					}
	},
);
