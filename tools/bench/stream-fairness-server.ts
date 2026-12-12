#!/usr/bin/env bun
/**
 * Gated cross-session fairness run: one native server writes to several
 * native clients, each session on its own rate-capped loopback path
 * (stream-rig.ts), with a small maxQueuedBytesGlobal so the sessions compete
 * for the server's global send half. It measures; it asserts nothing. The
 * scaled copy the default suite runs is
 * packages/webtransport/test/native/streams/server-send-fairness.test.ts.
 *
 *   STREAM_FAIRNESS_RUN=1 bun tools/bench/stream-fairness-server.ts   # every
 *       run, each its own process after a load preflight, summary written to
 *       stream-fairness-server-results.json (STREAM_FAIRNESS_OUT overrides)
 *   bun tools/bench/stream-fairness-server.ts --case x-stalled
 *
 * Server limits: 256 KiB per stream, 2 MiB per session (send half 1 MiB),
 * 3 MiB global (send half 1.5 MiB), backpressureTimeoutMs 5000.
 *
 * Cases:
 *   x           two supplier sessions keep 32 streams each writing 16 KiB
 *               for 9 s through 1.5 MiB/s paths, more than the global half
 *               holds; at 1.5 s four more sessions, read at loopback speed,
 *               each write two back-to-back 256 KiB writes on two streams
 *               and park behind them on the global send half
 *   x-stalled   one supplier and, in place of the other, a session whose peer
 *               reads nothing: written to first until its half is all but
 *               full, it pins about 1 MiB of the global half for the whole
 *               run, and a 16 KiB write of it is always waiting on its own
 *               half. It must delay nobody
 *
 * Per write of the parked sessions: outcome and when it resolved (a native
 * write resolves when its last piece is admitted). Per session: the longest
 * gap between resolved writes. The supplier's and the stalled session's
 * write counts and failures. The server's queuedBytesGlobal sampled every
 * 50 ms (its peak shows the global half was full) and after the run.
 */
import { resolve } from "node:path";
import type { Writable } from "node:stream";
import {
	connect,
	createServer,
	type ServerSession,
	WebTransport,
} from "../../packages/webtransport/src/index.ts";
import { loadWasmModule } from "../../packages/webtransport/test/helpers/wasm-availability.ts";
import { runCommand } from "./bench-lib.ts";
import {
	checkLoad,
	errorShape,
	load1m,
	sleep,
	type Throttle,
	throttle,
	within,
} from "./stream-rig.ts";

const KiB = 1024;
const MiB = 1024 * KiB;
const PATH_RATE = 1.5 * MiB;
const TIMEOUT_MS = 5000;
const SUPPLY_UNTIL_MS = 9000;
const PARK_AT_MS = 1500;
const WRITE_SETTLE_MS = 60_000;
const SERVER_LIMITS = {
	maxQueuedBytesPerStream: 256 * KiB,
	maxQueuedBytesPerSession: 2 * MiB,
	maxQueuedBytesGlobal: 3 * MiB,
	backpressureTimeoutMs: TIMEOUT_MS,
};
const PARKED_SESSIONS = 4;
const PARKED_STREAMS = 2;
const PARKED_WRITES = [256 * KiB, 256 * KiB];
const SUPPLY_STREAMS = 32;

type CaseName = "x" | "x-stalled";
type WriteRecord = { at: number; code: string | null };
type Role = "parked" | "supply" | "stalled";
type StreamRecord = { session: number; role: Role; writes: WriteRecord[] };

const wasm = await loadWasmModule();
const cert = JSON.parse(
	wasm.wt_generate_cert("localhost", 14, Math.floor(Date.now() / 1000) - 60),
) as { certPem: string; keyPem: string };

const percentile = (values: number[], p: number) => {
	if (values.length === 0) return null;
	const sorted = [...values].sort((a, b) => a - b);
	return Math.round(
		sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))] ?? 0,
	);
};

function nodeWrite(
	stream: Writable,
	bytes: Uint8Array,
): Promise<string | null> {
	return within(
		new Promise<string | null>((done) =>
			stream.write(bytes, (error) =>
				done(error ? (errorShape(error).code ?? "unknown") : null),
			),
		),
		WRITE_SETTLE_MS,
		"server write",
	);
}

/** The client side of one session: reads every incoming stream to its end
 * as fast as its path delivers, or, stalled, accepts nothing. */
function drainClient(client: WebTransport, stalled: boolean) {
	const seen = { bytes: 0 };
	if (stalled) return seen;
	void (async () => {
		const incoming = client.incomingUnidirectionalStreams.getReader();
		for (;;) {
			const next = await incoming.read();
			if (next.done) return;
			void (async () => {
				const reader = next.value.getReader();
				for (;;) {
					const chunk = await reader.read();
					if (chunk.done) return;
					seen.bytes += chunk.value.length;
				}
			})().catch(() => {});
		}
	})().catch(() => {});
	return seen;
}

/** Writes to the stalled session until the global send counter, which only
 * it uses so far, sits just under its session half: what its peer never
 * reads stays there for the whole run. No write of it ever waits. Returns
 * the bytes pinned and `spares` streams opened first: once the peer's
 * connection window is full, opening a stream to it waits for good. */
async function pin(
	session: ServerSession,
	queued: () => number,
	spares: number,
) {
	const target = SERVER_LIMITS.maxQueuedBytesPerSession / 2 - 8 * KiB;
	const streams = await Promise.all(
		Array.from({ length: 8 + spares }, () =>
			session.createUnidirectionalStream(),
		),
	);
	for (const stream of streams) stream.on("error", () => {});
	let i = 0;
	for (let settle = 0; settle < 5; settle++) {
		while (queued() + 16 * KiB <= target && i < 1024) {
			const code = await nodeWrite(
				streams[i++ % 8] as Writable,
				new Uint8Array(16 * KiB),
			);
			if (code) throw new Error(`pinning the stalled session failed: ${code}`);
		}
		await sleep(300);
	}
	return { pinned: queued(), spares: streams.slice(8) };
}

async function runCase(name: CaseName) {
	const sessions: ServerSession[] = [];
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits: SERVER_LIMITS,
		onSession: (s) => void sessions.push(s),
	});
	const paths: Throttle[] = [];
	const clients: WebTransport[] = [];
	const roles: Role[] = [
		name === "x-stalled" ? "stalled" : "supply",
		"supply",
		...new Array<Role>(PARKED_SESSIONS).fill("parked"),
	];
	const received: { bytes: number }[] = [];
	for (const role of roles) {
		const path =
			role === "supply" ? await throttle(server.address.port, PATH_RATE) : null;
		if (path) paths.push(path);
		const before = sessions.length;
		const root = await within(
			connect(`https://127.0.0.1:${path?.port ?? server.address.port}`, {
				tls: { insecureSkipVerify: true },
			}),
			10_000,
			"connect",
		);
		const client = new WebTransport(root);
		await within(client.ready, 10_000, "client ready");
		for (let i = 0; i < 500 && sessions.length === before; i++) await sleep(10);
		if (sessions.length === before) throw new Error("no server session");
		clients.push(client);
		received.push(drainClient(client, role === "stalled"));
	}

	const queued = () => server.metricsSnapshot().queuedBytesGlobal;
	const stalledAt = roles.indexOf("stalled");
	const stalled =
		stalledAt < 0
			? { pinned: 0, spares: [] }
			: await pin(sessions[stalledAt] as ServerSession, queued, 4);
	let peakGlobal = 0;
	const sampler = setInterval(() => {
		peakGlobal = Math.max(
			peakGlobal,
			server.metricsSnapshot().queuedBytesGlobal,
		);
	}, 50);
	const loadBefore = load1m();
	const start = performance.now();
	const now = () => Math.round(performance.now() - start);
	const records: StreamRecord[] = [];
	const writeLoop = async (
		session: number,
		role: Role,
		sizes: () => number | null,
		opened?: Writable,
	) => {
		const stream =
			opened ??
			(await (sessions[session] as ServerSession).createUnidirectionalStream());
		stream.on("error", () => {});
		const record: StreamRecord = { session, role, writes: [] };
		records.push(record);
		for (let size = sizes(); size !== null; size = sizes()) {
			const code = await nodeWrite(stream, new Uint8Array(size));
			record.writes.push({ at: now(), code });
			if (code) return;
		}
		stream.end();
	};
	// One 16 KiB write at a time on a spare stream, each refused by the
	// stalled session's own full half until it times out having admitted
	// nothing, so no reset ever frees the pinned bytes.
	const stalledWaiters = async (session: number) => {
		for (const spare of stalled.spares) {
			if (now() >= SUPPLY_UNTIL_MS) return;
			await writeLoop(session, "stalled", list([16 * KiB]), spare);
		}
	};
	const forTime = (size: number) => () =>
		now() < SUPPLY_UNTIL_MS ? size : null;
	const list = (sizes: number[]) => {
		let i = 0;
		return () => sizes[i++] ?? null;
	};
	try {
		const work: Promise<void>[] = [];
		roles.forEach((role, session) => {
			if (role === "stalled") {
				work.push(stalledWaiters(session));
			} else if (role === "supply") {
				for (let s = 0; s < SUPPLY_STREAMS; s++) {
					work.push(writeLoop(session, role, forTime(16 * KiB)));
				}
			}
		});
		await sleep(PARK_AT_MS);
		roles.forEach((role, session) => {
			if (role !== "parked") return;
			for (let s = 0; s < PARKED_STREAMS; s++) {
				work.push(writeLoop(session, role, list(PARKED_WRITES)));
			}
		});
		await within(Promise.all(work), 120_000, "writes");
		for (let i = 0; i < 200; i++) {
			const behind = roles.some((role, session) => {
				if (role === "stalled") return false;
				const written = records
					.filter((r) => r.session === session)
					.flatMap((r) => r.writes)
					.filter((w) => !w.code).length;
				return written > 0 && (received[session]?.bytes ?? 0) === 0;
			});
			if (!behind) break;
			await sleep(50);
		}
	} finally {
		clearInterval(sampler);
		for (const client of clients) {
			try {
				client.close();
			} catch {}
		}
		for (const path of paths) path.close();
		await within(server.close(), 10_000, "server close").catch(() => {});
	}
	const parked = records.filter((r) => r.role === "parked");
	const parkedWrites = parked.flatMap((r) => r.writes);
	const failed = parkedWrites.filter((w) => w.code);
	const codes: Record<string, number> = {};
	for (const w of failed) codes[w.code ?? ""] = (codes[w.code ?? ""] ?? 0) + 1;
	const gaps = parked.map((r) => {
		let prev = PARK_AT_MS;
		let gap = 0;
		for (const w of r.writes) {
			gap = Math.max(gap, w.at - prev);
			prev = w.at;
		}
		return gap;
	});
	const summary = (role: Role) => {
		const writes = records
			.filter((r) => r.role === role)
			.flatMap((r) => r.writes);
		const bad = writes.filter((w) => w.code);
		return {
			writes: writes.length,
			failed: bad.length,
			failCodes: [...new Set(bad.map((w) => w.code))],
		};
	};
	return {
		case: name,
		serverLimits: SERVER_LIMITS,
		pathRateBytesPerSec: PATH_RATE,
		load: [loadBefore, load1m()],
		parked: {
			sessions: PARKED_SESSIONS,
			writes: parkedWrites.length,
			writesOk: parkedWrites.length - failed.length,
			streamsComplete: parked.filter(
				(r) =>
					r.writes.length === PARKED_WRITES.length &&
					!r.writes.some((w) => w.code),
			).length,
			failCodes: codes,
			failAtMs: failed.length
				? [
						Math.min(...failed.map((w) => w.at)),
						Math.max(...failed.map((w) => w.at)),
					]
				: null,
			lastWriteDoneMs: parkedWrites.length
				? Math.max(...parkedWrites.map((w) => w.at))
				: null,
			longestGapMs: {
				p50: percentile(gaps, 0.5),
				max: percentile(gaps, 1),
				overHalfTimeout: gaps.filter((g) => g > TIMEOUT_MS / 2).length,
			},
		},
		supply: summary("supply"),
		stalled:
			name === "x-stalled"
				? { pinnedBytes: stalled.pinned, ...summary("stalled") }
				: undefined,
		peakQueuedBytesGlobal: peakGlobal,
		queuedBytesGlobalAfterClose: server.metricsSnapshot().queuedBytesGlobal,
		forwarderMaxDelayMs: Math.round(
			Math.max(
				0,
				...paths.map((p) => Math.max(p.maxDelayMs.up, p.maxDelayMs.down)),
			),
		),
	};
}

type Run = { case: CaseName; repeat: number };
const RUNS: Run[] = [
	{ case: "x", repeat: 3 },
	{ case: "x-stalled", repeat: 3 },
];

/** Waits for a 1-minute load under STREAM_FAIRNESS_MAX_LOAD (default 4). */
async function quietMachine(): Promise<string> {
	const max = Number(process.env.STREAM_FAIRNESS_MAX_LOAD ?? 4);
	for (let attempt = 0; attempt < 60; attempt++) {
		try {
			const line = checkLoad();
			if (load1m() < max) return line;
		} catch {}
		await sleep(10_000);
	}
	throw new Error(
		"stream-fairness-server: machine stayed busy; nothing measured",
	);
}

async function drive() {
	if (process.env.STREAM_FAIRNESS_RUN !== "1") {
		console.error(
			"stream-fairness-server: set STREAM_FAIRNESS_RUN=1 to run (minutes long, timing-sensitive)",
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
					["bun", "tools/bench/stream-fairness-server.ts", "--case", run.case],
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
		resolve(import.meta.dir, "stream-fairness-server-results.json");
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
	console.log(`stream-fairness-server: wrote ${out}`);
}

const caseIndex = process.argv.indexOf("--case");
const caseName =
	caseIndex > 0 ? (process.argv[caseIndex + 1] as CaseName) : null;
if (caseName) {
	const result = await within(runCase(caseName), 200_000, caseName);
	console.log(JSON.stringify(result));
	process.exit(0);
} else {
	await drive();
	process.exit(0);
}
