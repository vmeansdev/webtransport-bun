/**
 * Engine parity: datagrams (oversize sends, drops, concurrent and pending
 * reads, server byte budgets) on both engines, asserting equal normalised
 * results (rig: test/helpers/engine-parity-rig.ts).
 */
import { describe, expect, test } from "bun:test";
import { WebTransportError } from "../../src/index.js";
import {
	type BudgetRig,
	type ByobReader,
	type Engine,
	outcome,
	type ParityCase,
	settledWithin,
	startBudgetRig,
	WAIT_MS,
	withBudgetRig,
	withRig,
} from "../helpers/engine-parity-rig.js";
import {
	nextWithTimeout,
	readWithTimeout,
	sleep,
	waitFor,
	withTimeout,
} from "../helpers/harness.js";
import { wasmAvailable } from "../helpers/wasm-availability.js";

function quietDeadline(ms: number) {
	return (error: unknown) => {
		if (
			error instanceof Error &&
			error.message === `timeout after ${ms}ms: datagram`
		)
			return null;
		throw error;
	};
}

/**
 * A server with `maxDatagramSize: 500` and a client that allows 1200: the
 * client sends 500-, 501- and 900-byte datagrams. What the server delivers
 * and counts as dropped.
 */
async function inboundOversizeDatagrams(engine: Engine) {
	const rig = await startBudgetRig(engine, { maxDatagramSize: 500 });
	try {
		const incoming = rig.session.incomingDatagrams()[Symbol.asyncIterator]();
		const writer = rig.client.datagrams.writable.getWriter();
		const delivered: number[] = [];
		const offered = [500, 501, 900];
		expect(offered, "one byte beyond size limit").toEqual([500, 501, 900]);
		for (const size of offered) {
			await withTimeout(
				writer.write(new Uint8Array(size)),
				WAIT_MS,
				"oversize test write",
			);
		}
		writer.releaseLock();
		while (delivered.length < 4) {
			const next = await nextWithTimeout(incoming, 400, "datagram").catch(
				quietDeadline(400),
			);
			if (!next) break;
			if (next.done) throw new Error("unexpected datagram EOF");
			delivered.push(next.value.byteLength);
		}
		return { delivered, drops: rig.drops() };
	} finally {
		await rig.close();
	}
}

/**
 * `count` reads issued at once on a client's datagram readable of
 * `datagramsReadableType: "bytes"`, then one datagram sent per read, each
 * only after the previous read settled: every read gets its own datagram.
 */
async function concurrentDatagramReads(
	engine: Engine,
	mode: "default" | "byob",
	count: number,
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession({ datagramsReadableType: "bytes" });
		const session = await rig.session();
		const readable = client.datagrams.readable as ReadableStream<Uint8Array>;
		let byob = false;
		const read: () => Promise<{ done: boolean; value?: Uint8Array }> =
			mode === "byob"
				? (() => {
						byob = true;
						const r = (
							readable as unknown as {
								getReader(o: { mode: "byob" }): ByobReader;
							}
						).getReader({ mode: "byob" });
						return () =>
							readWithTimeout(
								r as unknown as Parameters<
									typeof readWithTimeout<Uint8Array, [Uint8Array]>
								>[0],
								WAIT_MS,
								"byob read",
								new Uint8Array(8),
							);
					})()
				: (() => {
						const r = readable.getReader();
						return () => readWithTimeout(r, WAIT_MS, "read");
					})();
		expect(byob, "exercise BYOB reader").toBe(mode === "byob");
		const reads = Array.from({ length: count }, () => read());
		const results: unknown[] = [];
		for (let i = 0; i < count; i++) {
			await withTimeout(
				session.sendDatagram(Uint8Array.of(i + 1)),
				WAIT_MS,
				"concurrent read datagram",
			);
			results.push(
				await outcome(async () => {
					const r = await withTimeout(
						reads[i] as Promise<{ value?: Uint8Array }>,
						2000,
						`datagram read ${i + 1}`,
					);
					expect(r).toHaveProperty("done", false);
					return Array.from(r.value ?? []);
				}),
			);
		}
		return results;
	});
}

/**
 * A read pending on a client's bytes datagram readable when `closer` ends
 * the session settles `done`, default and BYOB: a byte source must answer a
 * pending BYOB read with `respond(0)` after `close()`.
 */
async function pendingDatagramReadAtSessionEnd(
	engine: Engine,
	mode: "default" | "byob",
	closer: "client" | "server",
) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession({ datagramsReadableType: "bytes" });
		const session = await rig.session();
		const readable = client.datagrams.readable as ReadableStream<Uint8Array>;
		const pending =
			mode === "byob"
				? readWithTimeout(
						(
							readable as unknown as {
								getReader(o: { mode: "byob" }): ByobReader;
							}
						).getReader({ mode: "byob" }) as unknown as Parameters<
							typeof readWithTimeout<Uint8Array, [Uint8Array]>
						>[0],
						WAIT_MS,
						"pending byob read",
						new Uint8Array(1500),
					)
				: readWithTimeout(readable.getReader(), WAIT_MS, "pending read");
		// Let the read reach the source and park there before the close.
		expect(
			await settledWithin(pending, 100),
			"read must be pending before closing",
		).toBe("pending");
		if (closer === "client") client.close();
		else session.close();
		const r = await outcome(() => pending);
		return "error" in r ? r.error.code : (r.ok as { done: boolean }).done;
	});
}

/**
 * A client with a 4096-byte session budget that does not read while the
 * server sends 30 paced 1000-byte datagrams; then it reads what it kept.
 * Every datagram is either delivered or counted in the client's
 * `getStats().datagrams.droppedIncoming`.
 */
async function clientDatagramDrops(engine: Engine) {
	return withRig(engine, {}, async (rig) => {
		const client = await rig.wrapSession(
			{},
			{
				maxQueuedBytesPerSession: 4096,
				maxQueuedBytesPerStream: 4096,
			},
		);
		const session = await rig.session();
		const SENT = 30;
		for (let i = 0; i < SENT; i++) {
			await withTimeout(
				session.sendDatagram(new Uint8Array(1000).fill(i)),
				WAIT_MS,
				"paced send",
			);
			await sleep(5);
		}
		await sleep(300);
		const reader = client.datagrams.readable.getReader();
		const observed = new Set<number>();
		let delivered = 0;
		while (delivered <= SENT) {
			const next = await readWithTimeout(reader, 300, "datagram").catch(
				quietDeadline(300),
			);
			if (!next) break;
			if (next.done) throw new Error("early datagram close");
			const tag = next.value[0]!;
			expect(tag).toBeLessThan(SENT);
			expect(next.value).toEqual(new Uint8Array(1000).fill(tag));
			observed.add(tag);
			delivered++;
		}
		expect(
			observed.size,
			"delivered datagrams have unique sequence numbers",
		).toBe(delivered);
		reader.releaseLock();
		const stats = await withTimeout<{
			datagrams?: { droppedIncoming?: number };
		}>(client.getStats(), WAIT_MS, "getStats");
		const dropped = stats.datagrams?.droppedIncoming ?? 0;
		return {
			accounted: delivered + dropped,
			someDropped: dropped > 0,
			someDelivered: delivered > 0,
		};
	});
}

/** A budget no datagram of `NEVER_FITS` bytes can ever fit. */
const TINY_BUDGET = {
	maxQueuedBytesPerSession: 100,
	maxQueuedBytesPerStream: 100,
};
const NEVER_FITS = 200;
const SHORT_BACKPRESSURE_MS = 300;

/** How a send ended and whether it took about `expectedMs` or returned at once. */
async function timedSend(send: () => Promise<void>, expectedMs = 0) {
	const start = performance.now();
	let failure: unknown;
	const result = await outcome(() =>
		withTimeout(send(), WAIT_MS, "datagram send").catch((error) => {
			failure = error;
			throw error;
		}),
	);
	if ("error" in result) expect(failure).toBeInstanceOf(WebTransportError);
	const elapsed = performance.now() - start;
	const timing =
		elapsed < 100
			? "immediate"
			: expectedMs > 0 &&
					elapsed >= expectedMs - 50 &&
					elapsed < expectedMs + 1000
				? "after the timeout"
				: `${Math.round(elapsed)} ms`;
	return { result, timing };
}

function counterDelta(
	rig: BudgetRig,
	before: { wait: number; timeout: number },
) {
	const now = rig.counters();
	return {
		wait: now.wait - before.wait,
		timeout: now.timeout - before.timeout,
	};
}

/**
 * The client fills the server session's 2200-byte budget with one unread
 * 1050-byte datagram, so a 1200-byte server send cannot fit until the
 * application reads it.
 */
async function fillServerBudget(rig: BudgetRig) {
	const writer = rig.client.datagrams.writable.getWriter();
	await withTimeout(
		writer.write(new Uint8Array(1050).fill(1)),
		WAIT_MS,
		"client datagram write",
	);
	writer.releaseLock();
	const deadline = performance.now() + WAIT_MS;
	while (rig.session.metricsSnapshot().queuedBytes < 1050) {
		if (performance.now() > deadline) {
			throw new Error("server budget never filled");
		}
		await sleep(10);
	}
}

/**
 * Fill the server session's 2200-byte budget to 2100 bytes with two unread
 * datagrams, so a server send of more than 100 bytes waits while several of
 * them still fit under the 2200-byte cap on bytes waiting to be sent. Needs
 * {@link FULLY_FILLABLE_BUDGET}: native stops reading datagrams while one of
 * `maxDatagramSize` would not fit.
 */
async function fillServerBudgetFully(rig: BudgetRig) {
	const writer = rig.client.datagrams.writable.getWriter();
	for (let i = 0; i < 2; i++) {
		await withTimeout(
			writer.write(new Uint8Array(1050).fill(i + 1)),
			WAIT_MS,
			"client datagram write",
		);
	}
	writer.releaseLock();
	const deadline = performance.now() + WAIT_MS;
	while (rig.session.metricsSnapshot().queuedBytes < 2100) {
		if (performance.now() > deadline) {
			throw new Error("server budget never filled");
		}
		await sleep(10);
	}
}

const FILLABLE_BUDGET = {
	maxQueuedBytesPerSession: 2200,
	maxQueuedBytesPerStream: 2200,
};
const FULLY_FILLABLE_BUDGET = { ...FILLABLE_BUDGET, maxDatagramSize: 1050 };

function datagramBudgetCases(): ParityCase[] {
	return [
		{
			name: "a server sendDatagram on a full byte budget waits and sends once the application reads",
			expected: {
				whileFull: "pending",
				read: { ok: 1 },
				send: { ok: "undefined" },
				counters: { wait: 1, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(engine, FILLABLE_BUDGET, async (rig) => {
					await fillServerBudget(rig);
					const before = rig.counters();
					const send = rig.session.sendDatagram(new Uint8Array(1200));
					send.catch(() => {});
					const whileFull = await settledWithin(send, 200);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					const read = await outcome(async () => {
						const next = await nextWithTimeout(iterator, WAIT_MS, "read");
						expect(next.value, "entire budget filler delivered").toEqual(
							new Uint8Array(1050).fill(1),
						);
						return next.value?.[0];
					});
					const sent = await outcome(() => withTimeout(send, WAIT_MS, "send"));
					const peer = rig.client.datagrams.readable.getReader();
					const packet = await readWithTimeout(
						peer,
						WAIT_MS,
						"unblocked datagram",
					);
					expect(packet.value, "unblocked datagram reaches client").toEqual(
						new Uint8Array(1200),
					);
					peer.releaseLock();
					return {
						whileFull,
						read,
						send: sent,
						counters: counterDelta(rig, before),
					};
				});
			},
		},
		{
			name: "a server sendDatagram that never fits rejects with E_BACKPRESSURE_TIMEOUT after backpressureTimeoutMs",
			expected: {
				send: {
					result: {
						error: {
							code: "E_BACKPRESSURE_TIMEOUT",
							message: "E_BACKPRESSURE_TIMEOUT",
						},
					},
					timing: "after the timeout",
				},
				fits: { result: { ok: "undefined" }, timing: "immediate" },
				counters: { wait: 1, timeout: 1 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FILLABLE_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						await fillServerBudget(rig);
						const before = rig.counters();
						const send = await timedSend(
							() => rig.session.sendDatagram(new Uint8Array(1200)),
							SHORT_BACKPRESSURE_MS,
						);
						const counters = counterDelta(rig, before);
						const fits = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(50)),
						);
						return { send, fits, counters };
					},
				);
			},
		},
		{
			name: "a waiting server sendDatagram counts once in backpressureWaitCount however often it is retried",
			expected: {
				first: {
					result: {
						error: {
							code: "E_BACKPRESSURE_TIMEOUT",
							message: "E_BACKPRESSURE_TIMEOUT",
						},
					},
					timing: "after the timeout",
				},
				second: { ok: "undefined" },
				counters: { wait: 2, timeout: 1 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FILLABLE_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						await fillServerBudget(rig);
						const before = rig.counters();
						const firstSend = timedSend(
							() => rig.session.sendDatagram(new Uint8Array(1200)),
							SHORT_BACKPRESSURE_MS,
						);
						await sleep(50);
						const secondSend = rig.session.sendDatagram(new Uint8Array(50));
						secondSend.catch(() => {});
						expect(
							await settledWithin(secondSend, 30),
							"small follower cannot overtake head",
						).toBe("pending");
						const first = await firstSend;
						const second = await outcome(() =>
							withTimeout(secondSend, WAIT_MS, "second send"),
						);
						return { first, second, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		{
			name: "a server sendDatagram larger than maxQueuedBytesPerSession fails with E_QUEUE_FULL at once and never waits",
			expected: {
				send: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
				counters: { wait: 0, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...TINY_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						const before = rig.counters();
						const send = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(NEVER_FITS)),
						);
						return { send, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		{
			name: "a server sendDatagram that would take the bytes waiting to be sent past maxQueuedBytesPerSession fails with E_QUEUE_FULL at once",
			expected: {
				first: "pending",
				second: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
				counters: { wait: 1, timeout: 0 },
				firstAfterRead: { ok: "undefined" },
				afterRelease: { result: { ok: "undefined" }, timing: "immediate" },
			},
			async run(engine) {
				return withBudgetRig(engine, FILLABLE_BUDGET, async (rig) => {
					await fillServerBudget(rig);
					const before = rig.counters();
					const pending = rig.session.sendDatagram(new Uint8Array(1200));
					pending.catch(() => {});
					const first = await settledWithin(pending, 100);
					const second = await timedSend(() =>
						rig.session.sendDatagram(new Uint8Array(1200)),
					);
					const counters = counterDelta(rig, before);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					await nextWithTimeout(iterator, WAIT_MS, "read");
					const firstAfterRead = await outcome(() =>
						withTimeout(pending, WAIT_MS, "send"),
					);
					const afterRelease = await timedSend(() =>
						rig.session.sendDatagram(new Uint8Array(1200)),
					);
					expect(
						counterDelta(rig, before),
						"recovered send cannot add a wait",
					).toEqual({ wait: 1, timeout: 0 });
					return { first, second, counters, firstAfterRead, afterRelease };
				});
			},
		},
		{
			name: "server sendDatagrams waiting on backpressure hold at most maxQueuedBytesPerSession bytes: the rest of 20000 fail with E_QUEUE_FULL at once",
			expected: { waiting: 1, refused: 19_999, otherOutcomes: 0 },
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FILLABLE_BUDGET, backpressureTimeoutMs: 3000 },
					async (rig) => {
						await fillServerBudget(rig);
						const payload = new Uint8Array(1200);
						let refused = 0;
						let closed = 0;
						let otherOutcomes = 0;
						const sends = Array.from({ length: 20_000 }, () =>
							rig.session.sendDatagram(payload).then(
								() => {
									otherOutcomes += 1;
								},
								(error: { code?: string }) => {
									if (
										error instanceof WebTransportError &&
										error.code === "E_QUEUE_FULL"
									)
										refused += 1;
									else if (
										error instanceof WebTransportError &&
										error.code === "E_SESSION_CLOSED"
									)
										closed++;
									else otherOutcomes += 1;
								},
							),
						);
						const deadline = performance.now() + WAIT_MS;
						while (refused + otherOutcomes < 19_999) {
							if (performance.now() > deadline) break;
							await sleep(10);
						}
						const waiting = sends.length - refused - otherOutcomes;
						const result = { waiting, refused, otherOutcomes };
						rig.session.close({ code: 1 });
						await withTimeout(Promise.all(sends), WAIT_MS, "parked sends");
						expect({ closed, refused, otherOutcomes }).toEqual({
							closed: 1,
							refused: 19999,
							otherOutcomes: 0,
						});
						return result;
					},
				);
			},
		},
		{
			name: "an oversize server sendDatagram fails with E_QUEUE_FULL at once and never waits",
			expected: {
				send: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
				counters: { wait: 0, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{
						maxDatagramSize: 500,
						maxQueuedBytesPerSession: 8192,
						maxQueuedBytesPerStream: 8192,
						backpressureTimeoutMs: SHORT_BACKPRESSURE_MS,
					},
					async (rig) => {
						const before = rig.counters();
						const send = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(5000)),
						);
						const atBoundary = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(500)),
						);
						expect(
							atBoundary,
							"legal server boundary must fit independently of queue cap",
						).toEqual({ result: { ok: "undefined" }, timing: "immediate" });
						const aboveBoundary = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(501)),
						);
						expect(
							aboveBoundary,
							"one byte over server maximum must fail",
						).toEqual({
							result: {
								error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" },
							},
							timing: "immediate",
						});
						return { send, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		...(["server", "client"] as const).map(
			(closer): ParityCase => ({
				name: `a waiting server sendDatagram rejects with E_SESSION_CLOSED as soon as the ${closer} closes the session`,
				expected: {
					send: {
						result: {
							error: { code: "E_SESSION_CLOSED", message: "E_SESSION_CLOSED" },
						},
						timing: "immediate",
					},
					counters: { wait: 1, timeout: 0 },
				},
				async run(engine) {
					return withBudgetRig(
						engine,
						{ ...FILLABLE_BUDGET, backpressureTimeoutMs: 3000 },
						async (rig) => {
							await fillServerBudget(rig);
							const before = rig.counters();
							const pending = rig.session.sendDatagram(new Uint8Array(1200));
							pending.catch(() => {});
							expect(await settledWithin(pending, 100)).toBe("pending");
							if (closer === "server") rig.session.close({ code: 1 });
							else rig.client.close();
							const send = await timedSend(() => pending);
							return { send, counters: counterDelta(rig, before) };
						},
					);
				},
			}),
		),
		{
			name: "concurrent server sendDatagrams on a full budget each time out on their own deadline",
			expected: {
				sends: Array(5).fill({
					result: {
						error: {
							code: "E_BACKPRESSURE_TIMEOUT",
							message: "E_BACKPRESSURE_TIMEOUT",
						},
					},
					timing: "after the timeout",
				}),
				counters: { wait: 5, timeout: 5 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{
						...FULLY_FILLABLE_BUDGET,
						backpressureTimeoutMs: SHORT_BACKPRESSURE_MS,
					},
					async (rig) => {
						await fillServerBudgetFully(rig);
						const before = rig.counters();
						const sends = await Promise.all(
							Array.from({ length: 5 }, () =>
								timedSend(
									() => rig.session.sendDatagram(new Uint8Array(200)),
									SHORT_BACKPRESSURE_MS,
								),
							),
						);
						const counters = counterDelta(rig, before);
						// Launch a separate staggered pair while the input queue remains full.
						// A follower given the head deadline would expire roughly 150 ms early.
						const afterWave = rig.counters();
						const head = timedSend(
							() => rig.session.sendDatagram(new Uint8Array(200)),
							SHORT_BACKPRESSURE_MS,
						);
						expect(
							await settledWithin(head, 150),
							"head must survive stagger interval",
						).toBe("pending");
						const tail = timedSend(
							() => rig.session.sendDatagram(new Uint8Array(200)),
							SHORT_BACKPRESSURE_MS,
						);
						const expired = await head;
						expect(expired).toEqual({
							result: {
								error: {
									code: "E_BACKPRESSURE_TIMEOUT",
									message: "E_BACKPRESSURE_TIMEOUT",
								},
							},
							timing: "after the timeout",
						});
						expect(
							await settledWithin(tail, 20),
							"later send keeps its own deadline",
						).toBe("pending");
						expect(await tail).toEqual(expired);
						expect(counterDelta(rig, afterWave)).toEqual({
							wait: 2,
							timeout: 2,
						});
						return { sends, counters };
					},
				);
			},
		},
		{
			name: "concurrent server sendDatagrams on a full budget all send once the application reads",
			expected: {
				sends: Array(5).fill({ ok: "undefined" }),
				counters: { wait: 5, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(engine, FULLY_FILLABLE_BUDGET, async (rig) => {
					await fillServerBudgetFully(rig);
					const before = rig.counters();
					const pending = Array.from({ length: 5 }, () =>
						rig.session.sendDatagram(new Uint8Array(200)),
					);
					for (const p of pending) p.catch(() => {});
					expect(await settledWithin(Promise.race(pending), 100)).toBe(
						"pending",
					);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					await nextWithTimeout(iterator, WAIT_MS, "read");
					const sends = await Promise.all(
						pending.map((p) => outcome(() => withTimeout(p, WAIT_MS, "send"))),
					);
					const { wait, timeout } = counterDelta(rig, before);
					expect(wait, "each waiting call counts exactly once").toBe(5);
					return {
						sends,
						counters: { wait, timeout },
					};
				});
			},
		},
		{
			name: "two unread datagrams filling maxQueuedBytesPerSession are both delivered once the application reads",
			expected: { lengths: [1050, 1050], dropped: 0 },
			async run(engine) {
				return withBudgetRig(engine, FULLY_FILLABLE_BUDGET, async (rig) => {
					await fillServerBudgetFully(rig);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					const lengths: (number | string)[] = [];
					for (let i = 0; i < 2; i += 1) {
						const next = await nextWithTimeout(iterator, 1000, "read");
						expect(next.value, "independent unread payloads").toEqual(
							new Uint8Array(1050).fill(i + 1),
						);
						lengths.push(next && !next.done ? next.value.byteLength : "none");
					}
					return { lengths, dropped: rig.drops().dropped };
				});
			},
		},
		{
			name: "a server stream open waiting for a slot counts one refusal in limitExceededCount, however long it waits",
			expected: {
				plain: { error: { code: "E_LIMIT_EXCEEDED" } },
				waited: { error: { code: "E_BACKPRESSURE_TIMEOUT" } },
				counted: { plain: 1, waited: 1 },
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ maxStreamsPerSessionBidi: 1, backpressureTimeoutMs: 600 },
					async (rig) => {
						const session = rig.session as unknown as {
							createBidirectionalStream(options?: {
								waitUntilAvailable?: boolean;
							}): Promise<unknown>;
						};
						const held = await withTimeout(
							session.createBidirectionalStream(),
							WAIT_MS,
							"hold stream",
						);
						if (!held || typeof held !== "object")
							throw new Error("invalid slot owner");
						const owner = new WeakSet([held]);
						const code = async (open: () => Promise<unknown>) => {
							let failure: unknown;
							const result = await outcome(() =>
								withTimeout(open(), WAIT_MS, "open capped stream").catch(
									(error) => {
										failure = error;
										throw error;
									},
								),
							);
							expect(failure).toBeInstanceOf(WebTransportError);
							return "error" in result
								? { error: { code: result.error.code } }
								: result;
						};
						const before = rig.limitExceeded();
						const plain = await code(() => session.createBidirectionalStream());
						const afterPlain = rig.limitExceeded();
						const waiting = code(() =>
							session.createBidirectionalStream({ waitUntilAvailable: true }),
						);
						expect(
							await settledWithin(waiting, 50),
							"stream refusal must wait for available credit",
						).toBe("pending");
						const waited = await waiting;
						const counted = {
							plain: afterPlain - before,
							waited: rig.limitExceeded() - afterPlain,
						};
						// Still referenced: a collected native stream gives its slot back.
						expect(held).toBeDefined();
						expect(owner.has(held), "same live stream owner").toBe(true);
						return { plain, waited, counted };
					},
				);
			},
		},
		{
			name: "parked server sendDatagrams go out in call order and the waiting-bytes cap refuses the last call",
			// Two 1050-byte client datagrams leave 100 of the 2200 bytes; four
			// 500-byte sends fit under the 2200-byte cap on waiting bytes, the
			// fifth does not.
			expected: {
				refused: [{ tag: 5, code: "E_QUEUE_FULL" }],
				sent: [1, 2, 3, 4],
				received: [1, 2, 3, 4],
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{ ...FULLY_FILLABLE_BUDGET, backpressureTimeoutMs: 4000 },
					async (rig) => {
						await fillServerBudgetFully(rig);
						const sent: number[] = [];
						const reasons: unknown[] = [];
						const refused: { tag: number; code?: string }[] = [];
						const sends = [1, 2, 3, 4, 5].map((tag) =>
							rig.session.sendDatagram(new Uint8Array(500).fill(tag)).then(
								() => {
									sent.push(tag);
								},
								(error: { code?: string }) => {
									reasons.push(error);
									refused.push({ tag, code: error?.code });
								},
							),
						);
						await waitFor(
							() => refused.length,
							(n) => n > 0,
							WAIT_MS,
							5,
							"waiting-byte refusal",
						);
						expect(reasons[0], "typed waiting-byte refusal").toBeInstanceOf(
							WebTransportError,
						);
						expect(refused).toStrictEqual([{ tag: 5, code: "E_QUEUE_FULL" }]);
						expect(sent).toStrictEqual([]);
						const iterator = rig.session
							.incomingDatagrams()
							[Symbol.asyncIterator]();
						// One read frees 1050 bytes; each send gives its bytes back as
						// soon as it is out, so all four go through that gap.
						await nextWithTimeout(iterator, WAIT_MS, "read");
						await withTimeout(Promise.all(sends), WAIT_MS, "sends");
						const reader = rig.client.datagrams.readable.getReader();
						const received: number[] = [];
						for (let i = 0; i < 4; i += 1) {
							const { done, value } = await readWithTimeout(
								reader,
								WAIT_MS,
								"client datagram",
							);
							if (done) break;
							expect(value, "complete parked payload").toEqual(
								new Uint8Array(500).fill(i + 1),
							);
							received.push(value[0] as number);
						}
						reader.releaseLock();
						// Native callbacks can run out of order after FIFO transmission.
						return { refused, sent: sent.sort((a, b) => a - b), received };
					},
				);
			},
		},
		{
			name: "a client datagram send that does not fit its byte budget fails with E_QUEUE_FULL at once",
			expected: {
				write: {
					result: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
					timing: "immediate",
				},
			},
			async run(engine) {
				return withBudgetRig(
					engine,
					{},
					async (rig) => {
						const writer = rig.client.datagrams.writable.getWriter();
						const closed = writer.closed.then(
							() => null,
							(error) => error,
						);
						const write = await timedSend(() =>
							writer.write(new Uint8Array(NEVER_FITS)),
						);
						const rejection = await withTimeout(
							closed,
							WAIT_MS,
							"over-budget writer closed",
						);
						expect(
							rejection,
							"client writer errors on refused datagram",
						).toBeInstanceOf(WebTransportError);
						expect(rejection).toMatchObject({ code: "E_QUEUE_FULL" });
						writer.releaseLock();
						return { write };
					},
					{ ...TINY_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
				);
			},
		},
	];
}

const cases: ParityCase[] = [
	{
		name: "oversize sendDatagram is refused with E_QUEUE_FULL",
		expected: {
			serverSend: { error: { code: "E_QUEUE_FULL", message: "E_QUEUE_FULL" } },
			facadeWrite: { ok: "undefined" },
		},
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				let rootError: unknown;
				const serverSend = await outcome(() =>
					withTimeout(
						session.sendDatagram(new Uint8Array(5000)),
						WAIT_MS,
						"root oversize",
					).catch((error) => {
						rootError = error;
						throw error;
					}),
				);
				expect(rootError).toBeInstanceOf(WebTransportError);
				const writer = client.datagrams.writable.getWriter();
				// W3C: an oversize write is discarded and resolves.
				const bytes = new Uint8Array(5000);
				expect(bytes.length, "oversize facade input").toBeGreaterThan(
					client.datagrams.maxDatagramSize,
				);
				const facadeWrite = await outcome(() => writer.write(bytes));
				const incoming = session.incomingDatagrams()[Symbol.asyncIterator]();
				await withTimeout(
					writer.write(Uint8Array.of(17, 25)),
					WAIT_MS,
					"post-discard marker",
				);
				const marker = await nextWithTimeout(
					incoming,
					WAIT_MS,
					"post-discard marker",
				);
				expect(
					marker.value,
					"oversize facade write discarded before marker",
				).toEqual(Uint8Array.of(17, 25));
				expect(session.metricsSnapshot().datagramsIn).toBe(1);
				writer.releaseLock();
				return { serverSend, facadeWrite };
			});
		},
	},
	{
		name: "a client counts every inbound datagram it drops in getStats().datagrams.droppedIncoming",
		expected: { accounted: 30, someDropped: true, someDelivered: true },
		run: clientDatagramDrops,
	},
	{
		name: "an inbound datagram over the server's maxDatagramSize is dropped and counted in datagramsDropped and datagramsDroppedTooLarge",
		expected: { delivered: [500], drops: { dropped: 2, tooLarge: 2 } },
		run: inboundOversizeDatagrams,
	},
	...(["default", "byob"] as const).flatMap((mode) =>
		[2, 5].map(
			(count): ParityCase => ({
				name: `${count} concurrent ${mode} reads on a client's bytes datagram readable each get their own datagram, in order`,
				expected: Array.from({ length: count }, (_, i) => ({ ok: [i + 1] })),
				run: (engine) => concurrentDatagramReads(engine, mode, count),
			}),
		),
	),
	...(["default", "byob"] as const).flatMap((mode) =>
		(["client", "server"] as const).map(
			(closer): ParityCase => ({
				name: `a ${mode} read pending on a client's bytes datagram readable settles done when the ${closer} closes the session`,
				expected: true,
				run: (engine) => pendingDatagramReadAtSessionEnd(engine, mode, closer),
			}),
		),
	),
	...datagramBudgetCases(),
];

describe.skipIf(!wasmAvailable)("engine parity (native vs wasm)", () => {
	for (const c of cases) {
		test(c.name, async () => {
			const exercised: Engine[] = [];
			const run = (engine: Engine) => {
				exercised.push(engine);
				return c.run(engine);
			};
			const native = await run("native");
			const wasm = await run("wasm");
			expect(exercised, "exercise both implementations").toEqual([
				"native",
				"wasm",
			]);
			expect(wasm).toStrictEqual(native);
			expect(c).toHaveProperty("expected");
			expect(native).toStrictEqual(c.expected);
		}, 30_000);
	}
});
