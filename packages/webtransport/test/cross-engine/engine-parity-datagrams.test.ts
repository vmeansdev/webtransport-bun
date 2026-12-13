/**
 * Engine parity: datagrams (oversize sends, drops, concurrent and pending
 * reads, server byte budgets) on both engines, asserting equal normalised
 * results (rig: test/helpers/engine-parity-rig.ts).
 */
import { describe, expect, test } from "bun:test";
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
		for (const size of [500, 501, 900]) {
			await writer.write(new Uint8Array(size));
		}
		for (;;) {
			const next = await nextWithTimeout(incoming, 400, "datagram").catch(
				() => null,
			);
			if (!next || next.done) break;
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
		const read: () => Promise<{ done: boolean; value?: Uint8Array }> =
			mode === "byob"
				? (() => {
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
		const reads = Array.from({ length: count }, () => read());
		const results: unknown[] = [];
		for (let i = 0; i < count; i++) {
			await session.sendDatagram(Uint8Array.of(i + 1));
			results.push(
				await outcome(async () => {
					const r = await withTimeout(
						reads[i] as Promise<{ value?: Uint8Array }>,
						2000,
						`datagram read ${i + 1}`,
					);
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
		await sleep(100);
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
			await session.sendDatagram(new Uint8Array(1000).fill(i));
			await sleep(5);
		}
		await sleep(300);
		const reader = client.datagrams.readable.getReader();
		let delivered = 0;
		for (;;) {
			const next = await readWithTimeout(reader, 300, "datagram").catch(
				() => null,
			);
			if (!next || next.done) break;
			delivered++;
		}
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
	const result = await outcome(() =>
		withTimeout(send(), WAIT_MS, "datagram send"),
	);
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
	for (let i = 0; i < 2; i += 1) {
		await withTimeout(
			writer.write(new Uint8Array(1050).fill(1)),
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
						return next.value?.[0];
					});
					const sent = await outcome(() => withTimeout(send, WAIT_MS, "send"));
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
						let otherOutcomes = 0;
						const sends = Array.from({ length: 20_000 }, () =>
							rig.session.sendDatagram(payload).then(
								() => {
									otherOutcomes += 1;
								},
								(error: { code?: string }) => {
									if (error?.code === "E_QUEUE_FULL") refused += 1;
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
					{ ...TINY_BUDGET, backpressureTimeoutMs: SHORT_BACKPRESSURE_MS },
					async (rig) => {
						const before = rig.counters();
						const send = await timedSend(() =>
							rig.session.sendDatagram(new Uint8Array(5000)),
						);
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
							await sleep(100);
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
						return { sends, counters: counterDelta(rig, before) };
					},
				);
			},
		},
		{
			name: "concurrent server sendDatagrams on a full budget all send once the application reads",
			// Each failed attempt counts, and on native two sends retrying at
			// once can briefly crowd each other out, so only the floor is fixed.
			expected: {
				sends: Array(5).fill({ ok: "undefined" }),
				counters: { waitsAtLeastOnePerSend: true, timeout: 0 },
			},
			async run(engine) {
				return withBudgetRig(engine, FULLY_FILLABLE_BUDGET, async (rig) => {
					await fillServerBudgetFully(rig);
					const before = rig.counters();
					const pending = Array.from({ length: 5 }, () =>
						rig.session.sendDatagram(new Uint8Array(200)),
					);
					for (const p of pending) p.catch(() => {});
					await sleep(100);
					const iterator = rig.session
						.incomingDatagrams()
						[Symbol.asyncIterator]();
					await nextWithTimeout(iterator, WAIT_MS, "read");
					const sends = await Promise.all(
						pending.map((p) => outcome(() => withTimeout(p, WAIT_MS, "send"))),
					);
					const { wait, timeout } = counterDelta(rig, before);
					return {
						sends,
						counters: { waitsAtLeastOnePerSend: wait >= 5, timeout },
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
						const next = await nextWithTimeout(iterator, 1000, "read").catch(
							() => null,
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
						const held = await session.createBidirectionalStream();
						const code = async (open: () => Promise<unknown>) => {
							const result = await outcome(open);
							return "error" in result
								? { error: { code: result.error.code } }
								: result;
						};
						const before = rig.limitExceeded();
						const plain = await code(() => session.createBidirectionalStream());
						const afterPlain = rig.limitExceeded();
						const waited = await code(() =>
							session.createBidirectionalStream({ waitUntilAvailable: true }),
						);
						const counted = {
							plain: afterPlain - before,
							waited: rig.limitExceeded() - afterPlain,
						};
						// Still referenced: a collected native stream gives its slot back.
						expect(held).toBeDefined();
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
						const refused: { tag: number; code?: string }[] = [];
						const sends = [1, 2, 3, 4, 5].map((tag) =>
							rig.session.sendDatagram(new Uint8Array(500).fill(tag)).then(
								() => {
									sent.push(tag);
								},
								(error: { code?: string }) => {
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
						const write = await timedSend(() =>
							writer.write(new Uint8Array(NEVER_FITS)),
						);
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
		async run(engine) {
			return withRig(engine, {}, async (rig) => {
				const client = await rig.open();
				const session = await rig.session();
				const serverSend = await outcome(() =>
					session.sendDatagram(new Uint8Array(5000)),
				);
				const writer = client.datagrams.writable.getWriter();
				// W3C: an oversize write is discarded and resolves.
				const facadeWrite = await outcome(() =>
					writer.write(new Uint8Array(5000)),
				);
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
		const register = c.knownDivergence
			? (name: string, fn: () => Promise<void>, ms: number) =>
					test.todo(`${name} [${c.knownDivergence}]`, fn, ms)
			: test;
		if (c.knownDivergence && c.wasmMatchesExpected) {
			test(`${c.name} [wasm alone]`, async () => {
				expect(await c.run("wasm")).toStrictEqual(c.expected);
			}, 30_000);
		}
		register(
			c.name,
			async () => {
				const native = await c.run("native");
				const wasm = await c.run("wasm");
				expect(wasm).toStrictEqual(native);
				if ("expected" in c) expect(native).toStrictEqual(c.expected);
			},
			30_000,
		);
	}
});
