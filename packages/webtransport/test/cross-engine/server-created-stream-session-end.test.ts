/**
 * Streams the server opened and the application still holds give back their
 * slots when their session ends: server and session `streamsActive` read 0
 * on both server engines, for every client engine and ending (a vanished
 * peer included, which ends the session by its idle timeout), bidi and uni,
 * without garbage collection. Until 1.0.0 a native server kept them counted
 * (and against `maxStreamsGlobal`) until the collector finalised them.
 */
import { describe, expect, test } from "bun:test";
import { waitFor, withTimeout } from "../helpers/harness.js";
import {
	type Ending,
	type Engine,
	type Loose,
	openClient,
	startServer,
	WAIT_MS,
	writerOf,
} from "../helpers/session-end-writers.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";
import { finishSessionRig } from "./session-end-checks.js";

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
								await waitFor(
									() => rig.sessions.length,
									(n) => n > 0,
									WAIT_MS,
									5,
									"server session",
								);
								const session = rig.sessions[0];
								const held: Loose[] = [];
								// A weak membership check does not itself keep any owner alive.
								const opened = new WeakSet<object>();
								for (let i = 0; i < HELD; i++) {
									const stream =
										kind === "bidi"
											? await withTimeout(
													session.createBidirectionalStream(),
													WAIT_MS,
													"open bidi",
												)
											: await withTimeout(
													session.createUnidirectionalStream(),
													WAIT_MS,
													"open uni",
												);
									if (!stream || typeof stream !== "object")
										throw new Error("server open must return a stream");
									opened.add(stream);
									held.push(stream);
									await withTimeout(
										writerOf(`${kind} ${i}`, stream).write(Uint8Array.of(1)),
										WAIT_MS,
										"write",
									);
								}
								expect(held, "exercise three real server opens").toHaveLength(
									3,
								);
								expect(gauges(rig.srv, session)).toEqual({
									server: HELD,
									session: HELD,
								});

								let shutdown: Promise<unknown> | undefined;
								if (ending === "client close") peer.close();
								else if (ending === "session close") session.close();
								else if (ending === "server close")
									shutdown = withTimeout(
										Promise.resolve(rig.srv.close()),
										WAIT_MS,
										"server close",
									);
								else peer.vanish();
								const [, info] = await Promise.all([
									shutdown,
									withTimeout(
										session.closed,
										vanish ? 10_000 : WAIT_MS,
										"session.closed",
									),
								]);

								const expected =
									ending === "peer vanishes"
										? { code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" }
										: ending === "client close"
											? { code: 7, reason: "bye" }
											: ending === "session close"
												? { code: 0, reason: "" }
												: server === "native"
													? { code: 3993, reason: "E_SERVER_CLOSING" }
													: { code: 0, reason: "endpoint closed" };
								expect(
									info,
									"observable close pair must match the requested ending",
								).toMatchObject(expected);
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
								expect(new Set(held).size, "three distinct held streams").toBe(
									HELD,
								);
								expect(
									held.every(
										(stream) =>
											stream != null &&
											typeof stream === "object" &&
											opened.has(stream),
									),
									"all stream references retained",
								).toBe(true);
							} finally {
								await finishSessionRig(cleanups);
							}
						}, 30_000);
					}
	},
);
