#!/usr/bin/env bun
/**
 * Bulk stream lanes, the baseline for the native send-admission series:
 *
 * - A256 / A100: one uni stream whose writer outruns the wire, back-to-back
 *   awaited writes of 256 KiB (or 100 KiB) until LANE_A_BYTES are written.
 * - B: 64 uni streams writing one 256 KiB write each, all at once.
 *
 * Client and server are the same engine, on loopback; the server drains
 * every stream. A sample is the client-to-server throughput in MiB/s, timed
 * from the first write to the last byte and FIN read by the server.
 *
 *   bun tools/bench/stream-bulk.ts                   # 3 warmups + 15 rounds of
 *                                                      every lane, interleaved,
 *                                                      written to stream-bulk-results.json
 *   bun tools/bench/stream-bulk.ts --lane A256 --engine native   # one sample
 *
 * Every round is its own process (as bench-regress runs its scenarios) and
 * waits for scripts/check-load.sh to pass first; the load is recorded with it.
 */
import { resolve } from "node:path";
import { runCommand, sampleSummary } from "./bench-lib.ts";
import {
	checkLoad,
	type Engine,
	load1m,
	sleep,
	startPair,
	within,
} from "./stream-rig.ts";

const KiB = 1024;
const MiB = 1024 * KiB;
const LANE_A_BYTES = Number(process.env.STREAM_BULK_A_BYTES ?? 64 * MiB);
const LANE_B_STREAMS = 64;
const LANE_B_WRITE = 256 * KiB;
const ROUND_TIMEOUT_MS = 60_000;
const WARMUPS = Number(process.env.BENCH_WARMUPS ?? 3);
const ROUNDS = Number(process.env.BENCH_ROUNDS ?? 15);
const LOAD_RETRIES = 30;

type Lane = "A256" | "A100" | "B";
const LANES: Lane[] = ["A256", "A100", "B"];
const ENGINES: Engine[] = ["native", "wasm"];

type Sample = {
	lane: Lane;
	engine: Engine;
	bytes: number;
	ms: number;
	mibps: number;
	writes: number;
	load: number;
};

async function drainServer(
	session: Awaited<ReturnType<typeof startPair>>["session"],
	streams: number,
): Promise<number> {
	const incoming = session.incomingUnidirectionalStreams.getReader();
	const drains: Promise<number>[] = [];
	for (let i = 0; i < streams; i++) {
		const next = await incoming.read();
		if (next.done) throw new Error("server stopped accepting streams");
		const reader = (next.value as ReadableStream<Uint8Array>).getReader();
		drains.push(
			(async () => {
				let got = 0;
				for (;;) {
					const chunk = await reader.read();
					if (chunk.done) return got;
					got += chunk.value.length;
				}
			})(),
		);
	}
	const totals = await Promise.all(drains);
	return totals.reduce((a, b) => a + b, 0);
}

async function runLane(lane: Lane, engine: Engine): Promise<Sample> {
	const pair = await startPair({ server: engine, client: engine });
	try {
		const streams = lane === "B" ? LANE_B_STREAMS : 1;
		const received = drainServer(pair.session, streams);
		const start = performance.now();
		let bytes = 0;
		let writes = 0;
		if (lane === "B") {
			const payload = new Uint8Array(LANE_B_WRITE);
			await Promise.all(
				Array.from({ length: streams }, async () => {
					const writer = (
						await pair.client.createUnidirectionalStream()
					).getWriter();
					await writer.write(payload);
					await writer.close();
				}),
			);
			bytes = streams * LANE_B_WRITE;
			writes = streams;
		} else {
			const size = lane === "A256" ? 256 * KiB : 100 * KiB;
			const payload = new Uint8Array(size);
			const writer = (
				await pair.client.createUnidirectionalStream()
			).getWriter();
			while (bytes < LANE_A_BYTES) {
				await writer.write(payload);
				bytes += size;
				writes++;
			}
			await writer.close();
		}
		const got = await received;
		const ms = performance.now() - start;
		if (got !== bytes) throw new Error(`server read ${got} of ${bytes} bytes`);
		return {
			lane,
			engine,
			bytes,
			ms: Number(ms.toFixed(1)),
			mibps: Number((bytes / MiB / (ms / 1000)).toFixed(2)),
			writes,
			load: load1m(),
		};
	} finally {
		await pair.close();
	}
}

async function waitForQuietMachine(): Promise<string> {
	for (let attempt = 0; attempt < LOAD_RETRIES; attempt++) {
		try {
			return checkLoad();
		} catch {
			await sleep(10_000);
		}
	}
	throw new Error("stream-bulk: machine stayed busy; nothing measured");
}

async function drive() {
	const loadAtStart = await waitForQuietMachine();
	const cells = LANES.flatMap((lane) =>
		ENGINES.map((engine) => ({ lane, engine })),
	);
	const samples = new Map<string, Sample[]>();
	for (let round = 0; round < WARMUPS + ROUNDS; round++) {
		for (const { lane, engine } of cells) {
			await waitForQuietMachine();
			const out = await runCommand(
				[
					"bun",
					"tools/bench/stream-bulk.ts",
					"--lane",
					lane,
					"--engine",
					engine,
				],
				{},
				{ outerTimeoutMs: ROUND_TIMEOUT_MS + 10_000 },
			);
			const line = out.trim().split("\n").at(-1) ?? "";
			const sample = JSON.parse(line) as Sample;
			console.log(
				`${round < WARMUPS ? "warmup" : `round ${round - WARMUPS + 1}`} ${lane}/${engine}: ${sample.mibps} MiB/s (${sample.ms} ms, load ${sample.load})`,
			);
			if (round < WARMUPS) continue;
			const key = `${lane}/${engine}`;
			samples.set(key, [...(samples.get(key) ?? []), sample]);
		}
	}
	const lanes = Object.fromEntries(
		[...samples].map(([key, list]) => {
			const summary = sampleSummary(list.map((s) => s.mibps));
			const halfWidth = (summary.ci95High - summary.ci95Low) / 2;
			return [
				key,
				{
					unit: "MiB/s",
					summary,
					ci95HalfWidthRelative: Number((halfWidth / summary.mean).toFixed(4)),
					// Two runs this wide, the candidate 10% below, keep CIs apart.
					tenPercentDetectable: (2 * halfWidth) / summary.mean < 0.1,
					ms: list.map((s) => s.ms),
					load: list.map((s) => s.load),
				},
			];
		}),
	);
	const result = {
		createdAt: new Date().toISOString(),
		runtime: `bun ${Bun.version}`,
		platform: `${process.platform}/${process.arch}`,
		commit: (await Bun.$`git rev-parse HEAD`.text()).trim(),
		laneABytes: LANE_A_BYTES,
		laneB: { streams: LANE_B_STREAMS, writeBytes: LANE_B_WRITE },
		warmups: WARMUPS,
		rounds: ROUNDS,
		order: "rounds interleaved across lanes and engines, one process each",
		loadAtStart,
		lanes,
	};
	const out =
		process.env.STREAM_BULK_OUT ??
		resolve(import.meta.dir, "stream-bulk-results.json");
	await Bun.write(out, `${JSON.stringify(result, null, 2)}\n`);
	console.log(`stream-bulk: wrote ${out}`);
}

const args = new Map<string, string>();
for (let i = 2; i < process.argv.length; i += 2) {
	args.set(
		process.argv[i]?.replace(/^--/, "") ?? "",
		process.argv[i + 1] ?? "",
	);
}
const lane = args.get("lane") as Lane | undefined;
if (lane) {
	const engine = (args.get("engine") ?? "native") as Engine;
	if (!LANES.includes(lane) || !ENGINES.includes(engine)) {
		throw new Error(`stream-bulk: unknown lane ${lane} or engine ${engine}`);
	}
	const sample = await within(runLane(lane, engine), ROUND_TIMEOUT_MS, lane);
	console.log(JSON.stringify(sample));
	process.exit(0);
} else {
	await drive();
	process.exit(0);
}
