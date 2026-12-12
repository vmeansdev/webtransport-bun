#!/usr/bin/env bun
/**
 * Gated fairness run for concurrent stream writes, on real loopback endpoints
 * of both engines, through a rate-capping UDP forwarder for the slow-path
 * cases (stream-rig.ts). It measures; it asserts nothing. The scaled copy the
 * default suite runs is packages/webtransport/test/cross-engine/stream-send-fairness.test.ts.
 *
 *   STREAM_FAIRNESS_RUN=1 bun tools/bench/stream-fairness.ts       # every run,
 *       each its own process after scripts/check-load.sh, summary written to
 *       stream-fairness-results.json (STREAM_FAIRNESS_OUT overrides the path)
 *   bun tools/bench/stream-fairness.ts --case i-256 --client native --server native
 *
 * Cases:
 *   i-256   64 streams, one 256 KiB write each, path 1.5 MiB/s
 *   i-16    the same bytes as sixteen 16 KiB writes per stream
 *   ii      barging: 32 streams keep writing 16 KiB for 9 s; at 1 s eight more
 *           streams write 256 KiB once and park behind them (path 1.5 MiB/s)
 *   iii     lone writer, three back-to-back 256 KiB writes, path 40 KiB/s
 *   iv      64 streams, four back-to-back 256 KiB writes each, path 1.5 MiB/s
 *   v       receive mirror: 64 streams x 256 KiB into a server that reads all
 *           of them at 1.5 MiB/s in total (loopback), the writer patient (60 s
 *           timeout) so only the receiver can fail a stream; counts stopped streams
 *   vi-echo 128 streams x 256 KiB echoed by the server and read back (loopback)
 *   i-256-wide  i-256 with the writer's caps raised so all 64 writes are
 *           admitted at once: who waits is then decided below the admission
 *           line (write bridges and quinn)
 *   i-256-wide-rx  i-256-wide against a native server whose connection window
 *           is 64 MiB, so connection flow control never blocks a stream
 *
 * Per write: outcome, and when it resolved (a native write resolves when its
 * last piece is admitted, a wasm write when QUIC took its last byte). Per
 * stream: the time to the first resolved write and the longest gap between
 * resolved writes; at the receiver, first and last byte and the longest gap
 * between arrivals after the stream's first write resolved, which is the time
 * admitted bytes waited below the admission line. Native runs also sample the
 * await probe (client_stream::await_probe) every 50 ms.
 */
import { resolve } from "node:path";
import { __TESTING__ } from "../../packages/webtransport/src/internal.ts";
import { runCommand } from "./bench-lib.ts";
import {
	checkLoad,
	type Engine,
	errorShape,
	type Limits,
	load1m,
	type Pair,
	sleep,
	startPair,
	within,
} from "./stream-rig.ts";

const KiB = 1024;
const MiB = 1024 * KiB;
const PATH_RATE = 1.5 * MiB;
const DEFAULT_TIMEOUT_MS = 5000;
const WRITE_SETTLE_MS = 120_000;

type CaseName =
	| "i-256"
	| "i-16"
	| "ii"
	| "iii"
	| "iv"
	| "v"
	| "vi-echo"
	| "i-256-wide"
	| "i-256-wide-rx";

type WriteRecord = { at: number; code: string | null };

type StreamRecord = {
	id: number;
	role: "measured" | "supply";
	startAt: number;
	writes: WriteRecord[];
};

type Arrival = { first: number; last: number; bytes: number; times: number[] };

const percentile = (values: number[], p: number) => {
	if (values.length === 0) return null;
	const sorted = [...values].sort((a, b) => a - b);
	return Math.round(
		sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))] ?? 0,
	);
};

const stamp = (marks: Uint8Array, id: number) => {
	marks[0] = id & 255;
	marks[1] = id >> 8;
	return marks;
};

/** The server reads every incoming bidi stream, attributing bytes by the
 * stream id in its first two bytes. `pace` delays each read (the slow
 * consumer of case v); `echo` pipes each stream back instead. */
function serveBidi(
	pair: Pair,
	t0: () => number,
	opts: { echo?: boolean; paceRate?: number } = {},
) {
	const served = {
		arrivals: new Map<number, Arrival>(),
		readerErrors: [] as string[],
		closing: false,
	};
	const { arrivals } = served;
	let free = 0;
	const pace = async (bytes: number) => {
		if (!opts.paceRate) return;
		const now = performance.now();
		free = Math.max(free, now) + (bytes / opts.paceRate) * 1000;
		if (free - now >= 1) await sleep(free - now);
	};
	void (async () => {
		const incoming = pair.session.incomingBidirectionalStreams.getReader();
		for (;;) {
			const next = await incoming.read();
			if (next.done) return;
			const stream = next.value as {
				readable: ReadableStream<Uint8Array>;
				writable: WritableStream<Uint8Array>;
			};
			if (opts.echo) {
				stream.readable.pipeTo(stream.writable).catch(() => {});
				continue;
			}
			void (async () => {
				const reader = stream.readable.getReader();
				let arrival: Arrival | null = null;
				try {
					for (;;) {
						const chunk = await reader.read();
						if (chunk.done) return;
						const now = performance.now() - t0();
						if (!arrival) {
							const id = (chunk.value[0] ?? 0) | ((chunk.value[1] ?? 0) << 8);
							arrival = { first: now, last: now, bytes: 0, times: [] };
							arrivals.set(id, arrival);
						}
						arrival.last = now;
						arrival.bytes += chunk.value.length;
						arrival.times.push(now);
						await pace(chunk.value.length);
					}
				} catch (error) {
					if (!served.closing) {
						served.readerErrors.push(errorShape(error).code ?? "unknown");
					}
				}
			})();
		}
	})().catch(() => {});
	return served;
}

/** One stream writing `sizes` back to back; records when each write settled. */
async function writeStream(
	pair: Pair,
	id: number,
	sizes: number[],
	t0: () => number,
	role: StreamRecord["role"] = "measured",
	readEcho = false,
): Promise<StreamRecord & { echoed: number; written: number }> {
	const stream = await pair.client.createBidirectionalStream();
	const writer = stream.writable.getWriter();
	writer.closed.catch(() => {});
	let echoed = 0;
	let written = 0;
	const echo = readEcho
		? (async () => {
				const reader = stream.readable.getReader();
				for (;;) {
					const chunk = await reader.read();
					if (chunk.done) return;
					echoed += chunk.value.length;
				}
			})().catch(() => {})
		: null;
	const record: StreamRecord = {
		id,
		role,
		startAt: performance.now() - t0(),
		writes: [],
	};
	for (const size of sizes) {
		let code: string | null = null;
		try {
			await within(
				writer.write(stamp(new Uint8Array(size), id)),
				WRITE_SETTLE_MS,
				"write",
			);
		} catch (error) {
			code = errorShape(error).code ?? "unknown";
		}
		record.writes.push({ at: Math.round(performance.now() - t0()), code });
		if (code) break;
		written += size;
	}
	if (!record.writes.some((w) => w.code)) {
		await within(writer.close(), WRITE_SETTLE_MS, "close").catch(() => {});
		if (echo) await within(echo, 30_000, "echo drain").catch(() => {});
	}
	return { ...record, echoed, written };
}

function probeSampler(active: boolean) {
	const max: Record<string, number> = {};
	const area: Record<string, number> = {};
	if (!active) return { stop: () => ({ max, msInside: area }) };
	const timer = setInterval(() => {
		const snap = __TESTING__.nativeAwaitProbeSnapshotForTests() ?? {};
		for (const [key, value] of Object.entries(snap)) {
			max[key] = Math.max(max[key] ?? 0, value);
			area[key] = (area[key] ?? 0) + value * 50;
		}
	}, 50);
	return {
		stop: () => {
			clearInterval(timer);
			return { max, msInside: area };
		},
	};
}

function summarize(
	streams: (StreamRecord & { echoed: number; written: number })[],
	arrivals: Map<number, Arrival>,
	timeoutMs: number,
) {
	const measured = streams.filter((s) => s.role === "measured");
	const writes = measured.flatMap((s) => s.writes);
	const failed = writes.filter((w) => w.code);
	const codes: Record<string, number> = {};
	for (const w of failed) codes[w.code ?? ""] = (codes[w.code ?? ""] ?? 0) + 1;
	const firstAdmitted: number[] = [];
	const longestGap: number[] = [];
	const belowLine: number[] = [];
	const recvGapAfterAdmit: number[] = [];
	for (const s of measured) {
		const okAt = s.writes.filter((w) => !w.code).map((w) => w.at);
		const first = okAt[0];
		if (first !== undefined) firstAdmitted.push(first - s.startAt);
		let prev = s.startAt;
		let gap = 0;
		for (const at of s.writes.map((w) => w.at)) {
			gap = Math.max(gap, at - prev);
			prev = at;
		}
		longestGap.push(gap);
		const arrival = arrivals.get(s.id);
		if (arrival && first !== undefined) {
			const lastOk = okAt.at(-1) ?? first;
			belowLine.push(Math.max(0, arrival.last - lastOk));
			let last = first;
			let maxGap = 0;
			for (const t of arrival.times) {
				if (t < first) continue;
				maxGap = Math.max(maxGap, t - last);
				last = t;
			}
			recvGapAfterAdmit.push(maxGap);
		}
	}
	const supply = streams.filter((s) => s.role === "supply");
	const supplyWrites = supply.flatMap((s) => s.writes);
	return {
		streams: measured.length,
		writes: writes.length,
		writesOk: writes.length - failed.length,
		streamsComplete: measured.filter(
			(s) => s.writes.length > 0 && !s.writes.some((w) => w.code),
		).length,
		failCodes: codes,
		failAtMs: failed.length
			? [
					Math.min(...failed.map((w) => w.at)),
					Math.max(...failed.map((w) => w.at)),
				]
			: null,
		lastWriteDoneMs: writes.length
			? Math.max(...writes.map((w) => w.at))
			: null,
		firstAdmittedMs: {
			p50: percentile(firstAdmitted, 0.5),
			p90: percentile(firstAdmitted, 0.9),
			max: percentile(firstAdmitted, 1),
		},
		longestGapBetweenAdmissionsMs: {
			p50: percentile(longestGap, 0.5),
			max: percentile(longestGap, 1),
			overHalfTimeout: longestGap.filter((g) => g > timeoutMs / 2).length,
		},
		receiver: {
			streamsSeen: arrivals.size,
			bytes: [...arrivals.values()].reduce((a, b) => a + b.bytes, 0),
			firstByteMs: {
				p50: percentile(
					[...arrivals.values()].map((a) => a.first),
					0.5,
				),
				max: percentile(
					[...arrivals.values()].map((a) => a.first),
					1,
				),
			},
			lastByteMs: percentile(
				[...arrivals.values()].map((a) => a.last),
				1,
			),
			admittedToLastByteMs: {
				p50: percentile(belowLine, 0.5),
				max: percentile(belowLine, 1),
			},
			longestArrivalGapAfterAdmitMs: {
				p50: percentile(recvGapAfterAdmit, 0.5),
				max: percentile(recvGapAfterAdmit, 1),
				overHalfTimeout: recvGapAfterAdmit.filter((g) => g > timeoutMs / 2)
					.length,
			},
		},
		echoedFully: measured.filter((s) => s.written > 0 && s.echoed >= s.written)
			.length,
		supply: supply.length
			? {
					streams: supply.length,
					writes: supplyWrites.length,
					failed: supplyWrites.filter((w) => w.code).length,
				}
			: undefined,
	};
}

const WIDE_LIMITS: Limits = {
	maxQueuedBytesPerStream: 256 * KiB,
	maxQueuedBytesPerSession: 64 * MiB,
	maxQueuedBytesGlobal: 256 * MiB,
};

async function runCase(name: CaseName, client: Engine, server: Engine) {
	const timeoutMs = DEFAULT_TIMEOUT_MS;
	const rate =
		name === "iii"
			? 40 * KiB
			: name === "v" || name === "vi-echo"
				? undefined
				: PATH_RATE;
	const pair = await startPair({
		client,
		server,
		rate,
		// The receive mirror measures the receiver alone: a patient writer.
		clientLimits: name.startsWith("i-256-wide")
			? WIDE_LIMITS
			: name === "v"
				? { backpressureTimeoutMs: 60_000 }
				: undefined,
		...(name === "i-256-wide-rx"
			? {
					rootNativeServer: true,
					serverLimits: {
						receiveWindow: 64 * MiB,
						maxQueuedBytesPerSession: 64 * MiB,
					},
				}
			: {}),
	});
	let start = 0;
	const t0 = () => start;
	const served = serveBidi(pair, t0, {
		echo: name === "vi-echo",
		paceRate: name === "v" ? PATH_RATE : undefined,
	});
	const probe = probeSampler(client === "native" || server === "native");
	const loadBefore = load1m();
	start = performance.now();
	let streams: (StreamRecord & { echoed: number; written: number })[] = [];
	let probeOut: ReturnType<ReturnType<typeof probeSampler>["stop"]>;
	const range = (n: number) => Array.from({ length: n }, (_, i) => i);
	try {
		switch (name) {
			case "i-256":
			case "i-256-wide":
			case "i-256-wide-rx":
			case "v":
				streams = await Promise.all(
					range(64).map((i) => writeStream(pair, i, [256 * KiB], t0)),
				);
				break;
			case "i-16":
				streams = await Promise.all(
					range(64).map((i) =>
						writeStream(pair, i, new Array(16).fill(16 * KiB), t0),
					),
				);
				break;
			case "iii":
				streams = [
					await writeStream(pair, 0, new Array(3).fill(256 * KiB), t0),
				];
				break;
			case "iv":
				streams = await Promise.all(
					range(64).map((i) =>
						writeStream(pair, i, new Array(4).fill(256 * KiB), t0),
					),
				);
				break;
			case "vi-echo":
				streams = await Promise.all(
					range(128).map((i) =>
						writeStream(pair, i, [256 * KiB], t0, "measured", true),
					),
				);
				break;
			case "ii": {
				const supplyUntil = 9000;
				const supplyOne = async (id: number) => {
					const stream = await pair.client.createBidirectionalStream();
					const writer = stream.writable.getWriter();
					writer.closed.catch(() => {});
					const record: StreamRecord & { echoed: number; written: number } = {
						id,
						role: "supply",
						startAt: performance.now() - start,
						writes: [],
						echoed: 0,
						written: 0,
					};
					while (performance.now() - start < supplyUntil) {
						let code: string | null = null;
						try {
							await within(
								writer.write(stamp(new Uint8Array(16 * KiB), id)),
								WRITE_SETTLE_MS,
								"supply",
							);
						} catch (error) {
							code = errorShape(error).code ?? "unknown";
						}
						record.writes.push({
							at: Math.round(performance.now() - start),
							code,
						});
						if (code) break;
					}
					await within(writer.close(), WRITE_SETTLE_MS, "close").catch(
						() => {},
					);
					return record;
				};
				const supply = range(32).map((i) => supplyOne(1000 + i));
				await sleep(1000);
				const parked = range(8).map((i) =>
					writeStream(pair, i, [256 * KiB], t0),
				);
				streams = [
					...(await Promise.all(parked)),
					...(await Promise.all(supply)),
				];
				break;
			}
		}
		// Let admitted bytes reach the receiver before the session closes.
		for (let i = 0; i < 1200; i++) {
			const pending = streams.some(
				(s) =>
					s.role === "measured" &&
					!s.writes.some((w) => w.code) &&
					(served.arrivals.get(s.id)?.bytes ?? 0) < s.written,
			);
			if (!pending || name === "vi-echo") break;
			await sleep(50);
		}
		await sleep(300);
	} finally {
		served.closing = true;
		probeOut = probe.stop();
		await pair.close();
	}
	const throttleDelay = pair.throttle?.maxDelayMs;
	return {
		case: name,
		client,
		server,
		pathRateBytesPerSec: rate ?? null,
		backpressureTimeoutMs: timeoutMs,
		load: [loadBefore, load1m()],
		forwarderMaxDelayMs: throttleDelay
			? {
					up: Math.round(throttleDelay.up),
					down: Math.round(throttleDelay.down),
				}
			: null,
		...summarize(streams, served.arrivals, timeoutMs),
		readerErrors: served.readerErrors.length,
		readerErrorCodes: [...new Set(served.readerErrors)],
		awaitProbe: probeOut,
	};
}

type Run = { case: CaseName; client: Engine; server: Engine; repeat: number };

const RUNS: Run[] = [
	{ case: "i-256", client: "native", server: "native", repeat: 3 },
	{ case: "i-16", client: "native", server: "native", repeat: 3 },
	{ case: "i-256", client: "wasm", server: "native", repeat: 2 },
	{ case: "i-16", client: "wasm", server: "native", repeat: 2 },
	{ case: "i-256-wide", client: "native", server: "native", repeat: 3 },
	{ case: "i-256-wide", client: "wasm", server: "native", repeat: 2 },
	{ case: "i-256-wide-rx", client: "native", server: "native", repeat: 3 },
	{ case: "ii", client: "native", server: "native", repeat: 3 },
	{ case: "ii", client: "wasm", server: "native", repeat: 2 },
	{ case: "iii", client: "native", server: "native", repeat: 2 },
	{ case: "iii", client: "wasm", server: "native", repeat: 2 },
	{ case: "iv", client: "native", server: "native", repeat: 2 },
	{ case: "iv", client: "wasm", server: "native", repeat: 1 },
	{ case: "v", client: "native", server: "native", repeat: 3 },
	{ case: "v", client: "wasm", server: "wasm", repeat: 2 },
	{ case: "i-256", client: "wasm", server: "wasm", repeat: 3 },
	{ case: "vi-echo", client: "wasm", server: "wasm", repeat: 3 },
	{ case: "vi-echo", client: "native", server: "native", repeat: 2 },
];

async function quietMachine(): Promise<string> {
	for (let attempt = 0; attempt < 30; attempt++) {
		try {
			return checkLoad();
		} catch {
			await sleep(10_000);
		}
	}
	throw new Error("stream-fairness: machine stayed busy; nothing measured");
}

async function drive() {
	if (process.env.STREAM_FAIRNESS_RUN !== "1") {
		console.error(
			"stream-fairness: set STREAM_FAIRNESS_RUN=1 to run (minutes long, timing-sensitive)",
		);
		process.exit(2);
	}
	const only = process.env.STREAM_FAIRNESS_ONLY?.split(",");
	const results: unknown[] = [];
	for (const run of RUNS) {
		if (only && !only.includes(run.case)) continue;
		for (let r = 0; r < run.repeat; r++) {
			const loadLine = await quietMachine();
			let result: unknown;
			try {
				const out = await runCommand(
					[
						"bun",
						"tools/bench/stream-fairness.ts",
						"--case",
						run.case,
						"--client",
						run.client,
						"--server",
						run.server,
					],
					{},
					{ outerTimeoutMs: 240_000 },
				);
				result = {
					preflight: loadLine,
					...JSON.parse(
						out
							.trim()
							.split("\n")
							.findLast((l) => l.startsWith("{")) ?? "",
					),
				};
			} catch (error) {
				result = {
					...run,
					preflight: loadLine,
					error: String((error as Error)?.message ?? error).slice(-800),
				};
			}
			console.log(JSON.stringify(result));
			results.push(result);
		}
	}
	const out =
		process.env.STREAM_FAIRNESS_OUT ??
		resolve(import.meta.dir, "stream-fairness-results.json");
	await Bun.write(
		out,
		`${JSON.stringify(
			{
				createdAt: new Date().toISOString(),
				runtime: `bun ${Bun.version}`,
				platform: `${process.platform}/${process.arch}`,
				commit: (await Bun.$`git rev-parse HEAD`.text()).trim(),
				results,
			},
			null,
			2,
		)}\n`,
	);
	console.log(`stream-fairness: wrote ${out}`);
}

const args = new Map<string, string>();
for (let i = 2; i < process.argv.length; i += 2) {
	args.set(
		process.argv[i]?.replace(/^--/, "") ?? "",
		process.argv[i + 1] ?? "",
	);
}
const caseName = args.get("case") as CaseName | undefined;
if (caseName) {
	const result = await within(
		runCase(
			caseName,
			(args.get("client") ?? "native") as Engine,
			(args.get("server") ?? "native") as Engine,
		),
		200_000,
		caseName,
	);
	console.log(JSON.stringify(result));
	process.exit(0);
} else {
	await drive();
	process.exit(0);
}
