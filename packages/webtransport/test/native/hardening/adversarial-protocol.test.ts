/**
 * Protocol-level adversarial harness.
 *
 * Every other "adversarial/abuse" test drives the library's own well-formed
 * client (self-parity). This one spawns a raw QUIC/H3 attacker (crates/adversary,
 * built on quinn — not wtransport) that sends malformed H3 SETTINGS, invalid
 * frame types, truncated CONNECTs, stream/connection floods, garbage datagrams,
 * and reset storms directly at the addon server.
 *
 * The assertions are SAFETY properties, which are deterministic even though the
 * exact counter values are not:
 *   1. the server process does not crash, hang, or panic during the attack,
 *   2. a fresh LEGITIMATE library client can still connect + echo afterwards,
 *   3. sessions/streams settle back to ~0 (no leak),
 *   4. only the two legitimate echoes complete CONNECT.
 *
 * Separate well-formed connections isolate each refusal counter below.
 */

import { beforeAll, describe, expect, it } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { join, resolve } from "node:path";
import {
	connect,
	createServer,
	DEFAULT_LIMITS,
	E_LIMIT_EXCEEDED,
	E_RATE_LIMITED,
} from "../../../src/index.js";
import {
	collectWithTimeout,
	forEachWithTimeout,
	nextWithTimeout,
	readWithTimeout,
	withHarness,
	withTimeout,
} from "../../helpers/harness.js";
import { connectWithRetry, nextPort } from "../../helpers/network.js";

const BASE_PORT = 19100;
const REPO_ROOT = resolve(import.meta.dir, "../../../../..");
const ADVERSARY_BIN = join(
	REPO_ROOT,
	"target",
	"debug",
	process.platform === "win32" ? "adversary.exe" : "adversary",
);

// Per-operation deadline for the raw QUIC/H3 adversarial harness. Correctness
// is unaffected — an operation that never completes still fails — but a loaded
// CI runner doing debug-build QUIC handshakes needs headroom over the ~3.6s
// this takes locally, so the deadline scales up under CI.
const OP_DEADLINE_MS = process.env.CI ? 20000 : 5000;
const COLD_BUILD_TIMEOUT_MS = 10 * 60_000;

async function waitUntil(
	predicate: () => boolean,
	timeoutMs: number,
	stepMs = 50,
): Promise<boolean> {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		if (predicate()) return true;
		await Bun.sleep(stepMs);
	}
	return predicate();
}

async function legitimateEcho(port: number): Promise<void> {
	const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
		tls: { insecureSkipVerify: true },
	});
	try {
		// Bidi echo round-trip (connect() yields a Node-style duplex).
		const bidi = await client.createBidirectionalStream();
		const payload = Buffer.from("legit-echo");
		await new Promise<void>((res, rej) => {
			bidi.write(payload, (err: Error | null | undefined) =>
				err ? rej(err) : res(),
			);
		});
		await new Promise<void>((res, rej) => {
			bidi.end((err: Error | null | undefined) => (err ? rej(err) : res()));
		});
		const chunks = await collectWithTimeout(
			bidi,
			OP_DEADLINE_MS,
			"adversarial protocol legitimate echo bidi read",
		);
		expect(Buffer.concat(chunks)).toEqual(payload);

		// Datagram echo round-trip.
		await client.sendDatagram(new Uint8Array([9, 8, 7]));
		const iter = client.incomingDatagrams()[Symbol.asyncIterator]();
		const got = await nextWithTimeout(
			iter,
			2000,
			"adversarial protocol legitimate echo datagram read",
		);
		expect(got.done).toBe(false);
		expect(Array.from(got.value ?? [])).toEqual([9, 8, 7]);
	} finally {
		client.close();
	}
}

describe("adversarial protocol harness (raw QUIC/H3)", () => {
	beforeAll(() => {
		// Ensure the attacker binary exists; build if a previous `cargo build`
		// hasn't produced it yet. Kept in beforeAll so the (slow) compile is not
		// attributed to a test's timeout.
		if (!existsSync(ADVERSARY_BIN)) {
			const build = spawnSync("cargo", ["build", "-p", "adversary"], {
				cwd: REPO_ROOT,
				stdio: "inherit",
				timeout: COLD_BUILD_TIMEOUT_MS,
				killSignal: "SIGKILL",
			});
			if (build.error || build.status !== 0 || !existsSync(ADVERSARY_BIN)) {
				const cause =
					(build.error as NodeJS.ErrnoException | undefined)?.code ===
					"ETIMEDOUT"
						? `timed out after ${COLD_BUILD_TIMEOUT_MS} ms`
						: (build.error?.message ??
							(build.signal
								? `signal ${build.signal}`
								: `exit ${build.status}`));
				throw new Error(
					`cargo build -p adversary in ${REPO_ROOT}: ${cause}. Expected fixture at ${ADVERSARY_BIN}. Check Cargo output and CARGO_TARGET_DIR.`,
				);
			}
		}
		expect(existsSync(ADVERSARY_BIN)).toBe(true);
	}, COLD_BUILD_TIMEOUT_MS + 5_000);

	for (const capped of [true, false]) {
		const mode = capped ? "two handshake slots" : "default handshake headroom";
		it(`survives a raw malformed-protocol attack and keeps serving with ${mode}`, async () => {
			await withHarness(async (h) => {
				const port = nextPort(BASE_PORT, 400);

				// A cap refusal can prevent the fixture's connected phase. A
				// fresh listener with default headroom must complete that phase.
				const maxHandshakesInFlight = capped
					? 2
					: DEFAULT_LIMITS.maxHandshakesInFlight;
				let incomingFailures = 0;
				const server = h.track(
					createServer({
						port,
						tls: { certPem: "", keyPem: "" },
						limits: {
							maxHandshakesInFlight,
							handshakeTimeoutMs: 1500,
							maxStreamsPerSessionBidi: 8,
							maxStreamsPerSessionUni: 8,
							maxDatagramSize: 512,
						},
						rateLimits: { handshakesBurst: 8, handshakesPerSec: 8 },
						// Inspect the incoming-handshake event locally without printing peer details.
						debug: true,
						log: ({ level, msg }) => {
							if (
								level === "warn" &&
								msg.includes("handshake failed (incoming_session)")
							)
								incomingFailures++;
						},
						onSession: async (s) => {
							void (async () => {
								await forEachWithTimeout(
									s.incomingDatagrams(),
									OP_DEADLINE_MS,
									"adversarial protocol server incoming datagram",
									async (d) => {
										await s.sendDatagram(d);
									},
								);
							})().catch(() => {});
							void (async () => {
								await forEachWithTimeout(
									s.incomingBidirectionalStreams,
									OP_DEADLINE_MS,
									"adversarial protocol server incoming bidi",
									async (duplex) => {
										void (async () => {
											const reader = duplex.readable.getReader();
											const chunks: Uint8Array[] = [];
											while (true) {
												const { done, value } = await readWithTimeout(
													reader,
													OP_DEADLINE_MS,
													"adversarial protocol server bidi read",
												);
												if (done || value === undefined) break;
												chunks.push(value);
											}
											if (chunks.length > 0) {
												const writer = duplex.writable.getWriter();
												await writer.write(
													Buffer.concat(chunks.map((c) => Buffer.from(c))),
												);
												await writer.close();
											}
										})().catch(() => {});
									},
								);
							})().catch(() => {});
						},
					}),
				);

				// The cumulative count cannot miss a short-lived admitted session.
				expect(server.metricsSnapshot().handshakeLatency?.count).toBe(0);
				await legitimateEcho(port);
				const beforeFixture = server.metricsSnapshot();
				expect(beforeFixture.handshakeLatency?.count).toBe(1);
				const priorFailures = incomingFailures;

				// Unleash the raw QUIC/H3 attacker.
				const proc = Bun.spawn(
					[ADVERSARY_BIN, `127.0.0.1:${port}`, "localhost"],
					{ stdout: "pipe", stderr: "pipe" },
				);
				let peakHandshakesInFlight = 0;
				let peakSessionTasksActive = 0;
				const sampler = setInterval(() => {
					const sample = server.metricsSnapshot();
					peakHandshakesInFlight = Math.max(
						peakHandshakesInFlight,
						sample.handshakesInFlight,
					);
					peakSessionTasksActive = Math.max(
						peakSessionTasksActive,
						sample.sessionTasksActive,
					);
				}, 5);
				let exitCode: number | "timeout";
				try {
					exitCode = await Promise.race([
						proc.exited,
						Bun.sleep(30000).then(() => "timeout" as const),
					]);
				} finally {
					clearInterval(sampler);
				}
				if (exitCode === "timeout") {
					proc.kill();
					throw new Error("adversary binary did not exit within 30s");
				}
				expect(peakHandshakesInFlight).toBeLessThanOrEqual(
					maxHandshakesInFlight,
				);
				// A task can outlive its handshake permit. Observe overlap here
				// and verify actual task drain below.
				console.info(`sampled session task peak: ${peakSessionTasksActive}`);
				// A fixture can reach its final marker after reporting that it
				// skipped the connected phase. Check completion and diagnostics.
				const output = await new Response(proc.stdout).text();
				const diagnostics = await new Response(proc.stderr).text();
				expect(exitCode, diagnostics).toBe(0);
				expect(output.trim()).toBe("adversary: all attacks sent");

				// (1) Server did not crash: metrics still readable.
				const during = server.metricsSnapshot();
				const refusals =
					during.limitExceededCount - beforeFixture.limitExceededCount;
				if (
					capped &&
					diagnostics.trim() ===
						"adversary: victim connect failed: aborted by peer: the server refused to accept a new connection"
				) {
					expect(refusals).toBeGreaterThan(0);
				} else {
					expect(diagnostics.trim()).toMatch(
						/^adversary: stream_flood opened uni=\d+ bi=\d+$/,
					);
				}
				// Independently require server-side evidence of a failed
				// incoming handshake or a recorded limit refusal.
				expect(incomingFailures > priorFailures || refusals > 0).toBe(true);
				expect(typeof during.sessionsActive).toBe("number");
				expect(during.handshakeLatency?.count).toBe(1);

				// (2) A fresh legitimate client can STILL connect + echo.
				await legitimateEcho(port);

				// (3) No leak: sessions, streams, in-flight handshakes and queued
				// bytes all settle back to zero once the attacker and the legit
				// clients disconnect. This also proves the junk never leaked a
				// phantom WebTransport session — raw pre-CONNECT traffic is
				// absorbed by the H3 layer and never becomes a session.
				const settled = await waitUntil(() => {
					const m = server.metricsSnapshot();
					return (
						m.sessionsActive === 0 &&
						m.streamsActive === 0 &&
						m.handshakesInFlight === 0 &&
						m.sessionTasksActive === 0 &&
						m.queuedBytesGlobal === 0
					);
				}, 12000);
				const final = server.metricsSnapshot();
				expect(settled).toBe(true);
				expect(final.sessionsActive).toBe(0);
				expect(final.streamsActive).toBe(0);
				expect(final.handshakesInFlight).toBe(0);
				expect(final.queuedBytesGlobal).toBe(0);
				expect(final.sessionTasksActive).toBe(0);

				// (4) Exactly one further admission for the post-workload echo.
				expect(final.handshakeLatency?.count).toBe(2);

				// Raw traffic may hit pre-CONNECT limits. Its exact refusal
				// counts depend on scheduling, so check only their shape here.
				console.info(
					`adversarial-protocol counters: rateLimited=${final.rateLimitedCount} ` +
						`limitExceeded=${final.limitExceededCount} ` +
						`datagramsDropped=${final.datagramsDropped}`,
				);
				expect(final.rateLimitedCount).toBeGreaterThanOrEqual(0);
				expect(final.limitExceededCount).toBeGreaterThanOrEqual(0);
			});
		}, 60000);
	}
});

describe("native admission counter isolation", () => {
	for (const { cause, limits, rateLimits, code, rateDelta, capacityDelta } of [
		{
			cause: "per-IP burst",
			limits: { maxSessions: 4 },
			rateLimits: { handshakesBurst: 1, handshakesPerSec: 1 },
			code: E_RATE_LIMITED,
			rateDelta: 1,
			capacityDelta: 0,
		},
		{
			cause: "session capacity",
			limits: { maxSessions: 1 },
			rateLimits: { handshakesBurst: 4, handshakesPerSec: 4 },
			code: E_LIMIT_EXCEEDED,
			rateDelta: 0,
			capacityDelta: 1,
		},
	]) {
		it(`counts one refusal at ${cause} without admitting a second session`, async () => {
			await withHarness(async (h) => {
				let admitted!: () => void;
				const admission = new Promise<void>((resolve) => {
					admitted = resolve;
				});
				const server = h.track(
					createServer({
						host: "127.0.0.1",
						port: 0,
						tls: { certPem: "", keyPem: "" },
						limits,
						rateLimits,
						onSession: () => admitted(),
					}),
				);
				const dial = () =>
					connect(`https://127.0.0.1:${server.address.port}`, {
						tls: { insecureSkipVerify: true },
					}).then((client) => h.track(client));
				// Hold the first admission. Its per-IP slot remains occupied
				// even if the handshake token bucket has already refilled.
				expect(server.metricsSnapshot().handshakeLatency?.count).toBe(0);
				await dial();
				await withTimeout(
					admission,
					OP_DEADLINE_MS,
					"server accepted first session",
				);
				const before = server.metricsSnapshot();
				expect(before.handshakeLatency?.count).toBe(1);
				expect(before.sessionsActive).toBe(1);
				await expect(dial()).rejects.toMatchObject({ code });
				const after = server.metricsSnapshot();
				expect(after.rateLimitedCount - before.rateLimitedCount).toBe(
					rateDelta,
				);
				expect(after.limitExceededCount - before.limitExceededCount).toBe(
					capacityDelta,
				);
				expect(after.handshakeLatency?.count).toBe(1);
				expect(after.sessionsActive).toBe(1);
			});
		}, 20000);
	}
});
