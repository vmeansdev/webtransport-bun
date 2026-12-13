import { describe, expect, test } from "bun:test";
import {
	__TESTING__,
	connect,
	createServer,
	WT_STOP_SENDING,
} from "../../../src/index.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";

// Regression falsifier for the 24h-soak OOM (run 31134714109): Bun <=1.3.13
// retained one WritableStream + one rejection Error for every server bidi
// stream whose writer.close() rejected — the exact teardown path taken when
// a peer drops its receive half (quinn sends STOP_SENDING immediately, as
// the Rust load-client does by design). Under load that compounded at
// ~670MB/h committed until the kernel OOM-killed the soak. On a healthy
// runtime the count stays flat no matter how many streams have churned.
describe("server stream retention", () => {
	test("bidi streams torn down by peer STOP_SENDING do not accumulate WritableStreams", async () => {
		const { heapStats } = await import("bun:jsc");
		const ROUNDS = 400;
		const STOP_CODE = 41;

		let handled = 0;
		let closeRejected = 0;
		const unexpected: unknown[] = [];
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: "", keyPem: "" },
			onSession: async (session) => {
				void (async () => {
					const reader = session.incomingBidirectionalStreams.getReader();
					try {
						while (true) {
							const next = await readWithTimeout(
								reader,
								60_000,
								"server incoming bidi accept loop",
							);
							if (next.done) return;
							const duplex = next.value;
							void (async () => {
								try {
									const bodyReader = duplex.readable.getReader();
									try {
										while (true) {
											const chunk = await readWithTimeout(
												bodyReader,
												15_000,
												"server bidi body drain",
											);
											if (chunk.done) break;
										}
									} finally {
										bodyReader.releaseLock();
									}
									const writer = duplex.writable.getWriter();
									try {
										await writer.close();
									} catch (error) {
										const fault = error as {
											code?: string;
											streamErrorCode?: number;
										};
										if (
											fault?.code !== "E_STOP_SENDING" ||
											fault.streamErrorCode !== STOP_CODE
										) {
											unexpected.push(error);
											return;
										}
										// Peer STOP_SENDING races this close — expected, and
										// the rejection IS the leaking code path; counted so
										// the test cannot pass without exercising it.
										closeRejected++;
									} finally {
										writer.releaseLock();
									}
								} finally {
									handled++;
								}
							})();
						}
					} catch {
						// session teardown
					} finally {
						try {
							reader.releaseLock();
						} catch {}
					}
				})();
			},
		});

		const client = await connect(`https://127.0.0.1:${server.address.port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			const payload = Buffer.from(`load:bidi:${"x".repeat(64)}`);
			for (let i = 0; i < ROUNDS; i++) {
				const stream = await client.createBidirectionalStream();
				// Mirror the Rust load-client dropping `_recv` at open. The call is
				// asserted, not optional: if the symbol ever moves, this test must
				// fail loudly rather than silently stop exercising the leak path.
				const stopSending = (
					stream as unknown as {
						[WT_STOP_SENDING]?: (code?: number) => void;
					}
				)[WT_STOP_SENDING];
				expect(typeof stopSending).toBe("function");
				stopSending?.call(stream, STOP_CODE);
				await new Promise<void>((res, rej) =>
					stream.write(payload, (e: Error | null | undefined) =>
						e ? rej(e) : res(),
					),
				);
				await new Promise<void>((res, rej) =>
					stream.end((e?: Error | null) => (e ? rej(e) : res())),
				);
				// Never read the receive half.
			}

			const deadline = Date.now() + 15_000;
			while (handled < ROUNDS && Date.now() < deadline) {
				await Bun.sleep(50);
			}
			expect(unexpected).toEqual([]);
			expect(handled).toBeGreaterThanOrEqual(ROUNDS * 0.95);
			// The leak fires on REJECTED close; if closes start resolving the
			// test would go vacuous without this.
			expect(closeRejected).toBeGreaterThanOrEqual(ROUNDS * 0.95);

			Bun.gc(true);
			await Bun.sleep(100);
			Bun.gc(true);
			// A live writable keeps both heap keys visible even when the
			// workload retained none. A renamed key must fail this test.
			const probe = new WritableStream();
			const counts = heapStats().objectTypeCounts as Record<string, number>;
			for (const type of [
				"WritableStream",
				"WritableStreamDefaultController",
			]) {
				const count = counts[type];
				expect(count).toBeGreaterThan(0);
				// Leaky runtimes retain ~400 instances. Allow the same fewer
				// than 50 transient objects after excluding our live probe.
				expect(count! - 1).toBeLessThan(50);
			}
			await probe.close();
		} finally {
			client.close();
			await server.close();
		}
	}, 60_000);

	// Regression falsifiers for the napi rejection-leak complex (see
	// docs/superpowers/plans/2026-08-13-napi-rejection-leak-and-teardown-
	// defects.md): rejected async napi calls leaked a strong self-ref per
	// call under Bun, permanently pinning stream handles (+~1.2KB native
	// each — the 2h-soak committed ratchet), which in turn withheld QUIC
	// stream credit until opens wedged forever (~200 opens) and broke
	// end() callbacks ('error' instead of 'finish' on teardown races).
	// Hot methods now resolve never-reject sentinels; these tests pin all
	// three observable recoveries.
	test("churned streams free their native handles, keep opens un-wedged, and fire end callbacks", async () => {
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: "", keyPem: "" },
			onSession: async (session) => {
				void (async () => {
					const reader = session.incomingBidirectionalStreams.getReader();
					try {
						while (true) {
							const next = await readWithTimeout(
								reader,
								60_000,
								"server incoming bidi accept loop",
							);
							if (next.done) return;
							const duplex = next.value;
							void (async () => {
								try {
									const r = duplex.readable.getReader();
									while (
										!(
											await readWithTimeout(r, 15_000, "server bidi body drain")
										).done
									) {
										// drain to EOF
									}
									r.releaseLock();
								} catch {
									// teardown races expected
								}
							})();
						}
					} catch {
						// session teardown
					} finally {
						try {
							reader.releaseLock();
						} catch {}
					}
				})();
			},
		});
		const client = await connect(`https://127.0.0.1:${server.address.port}`, {
			tls: { insecureSkipVerify: true },
		});
		try {
			// D3 shape: open+destroy churn far past the pre-fix wedge point
			// (~200 opens exhausted MAX_STREAMS credit forever). Bounded per
			// open so a regression fails fast instead of hanging the suite.
			const CHURN = 300;
			for (let i = 0; i < CHURN; i++) {
				const stream = await withTimeout(
					client.createBidirectionalStream(),
					5000,
					`open ${i} wedged: credit not returned`,
				);
				stream.on("error", () => {});
				stream.destroy();
			}

			// D2 shape: end() callback must fire promptly on a clean FIN with
			// a draining peer (pre-fix: never fired — finishWait rejections
			// surfaced as 'error', starving 'finish').
			let fired = 0;
			for (let i = 0; i < 10; i++) {
				const stream = await withTimeout(
					client.createBidirectionalStream(),
					5000,
					`clean open ${i}`,
				);
				try {
					await withTimeout(
						new Promise<void>((resolve, reject) => {
							stream.once("error", reject);
							stream.end(Buffer.from("payload"), (err?: Error | null) => {
								if (err) reject(err);
								else {
									fired++;
									resolve();
								}
							});
						}),
						2000,
						`clean FIN ${i}`,
					);
				} finally {
					stream.destroy();
				}
			}
			expect(fired).toBe(10);
		} finally {
			client.close();
			await server.close();
		}

		// Leak shape: churned handles must actually free — pre-fix each
		// rejecting teardown pinned its wrapper (bidiHandlesLive stayed in
		// the hundreds and protected objects accumulated ~1 per stream).
		await Bun.sleep(150);
		Bun.gc(true);
		await Bun.sleep(150);
		Bun.gc(true);
		const snapshot = __TESTING__.nativeStreamHandlesSnapshotForTests();
		expect(snapshot?.bidiHandlesLive).toBeLessThan(10);
	}, 60_000);
});
