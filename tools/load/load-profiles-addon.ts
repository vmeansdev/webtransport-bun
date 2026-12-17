#!/usr/bin/env bun
import { $ } from "bun";
import {
	createServer,
	type ServerSession,
} from "../../packages/webtransport/src/index.ts";

interface Profile {
	name: string;
	sessions: number;
	duration: number;
	dg: number;
	st: number;
	maxErr: number;
	rateLimits?: {
		handshakesBurst?: number;
		handshakesPerSec?: number;
		streamsPerSec?: number;
		streamsBurst?: number;
	};
	contention?: boolean;
	flood?: boolean;
	integrity?: boolean;
}
export const profiles: Profile[] = [
	{
		name: "handshake flood",
		sessions: 20,
		duration: 5,
		dg: 1,
		st: 1,
		maxErr: 5,
	},
	{
		name: "stream-open flood",
		sessions: 8,
		duration: 10,
		dg: 5,
		st: 50,
		maxErr: 0,
		// All 8 sessions share 127.0.0.1, so the default per-peer limiter
		// (200 streams/s, burst 400) would shed ~half of the 400/s flood by
		// design. Raise the limiter for this profile so maxErr=0 asserts the
		// data path services the full flood. The stream limiter's shed path
		// itself is unit-covered in crates/native/src/rate_limit.rs (no
		// profile exercises it end-to-end; the contention profile floods
		// the handshake limiter, not the stream limiter).
		rateLimits: { streamsPerSec: 600, streamsBurst: 1200 },
	},
	{
		name: "datagram flood",
		flood: true,
		sessions: 8,
		duration: 10,
		dg: 500,
		st: 2,
		maxErr: 0,
	},
	{
		name: "mixed realistic",
		sessions: 6,
		duration: 12,
		dg: 80,
		st: 8,
		maxErr: 0,
	},
	{
		name: "contention (P2.3-A)",
		contention: true,
		sessions: 12,
		duration: 8,
		dg: 60,
		st: 15,
		maxErr: 8,
		rateLimits: { handshakesBurst: 4, handshakesPerSec: 10 },
	},
];

// Separate JS integrity control. It never replaces any native discard shape.
profiles.push({
	name: "JS payload and FIN",
	sessions: 2,
	duration: 3,
	dg: 10,
	st: 4,
	maxErr: 0,
	integrity: true,
});

function check(value: unknown, reason: string): asserts value {
	if (!value) throw new Error(reason);
}
async function bounded<T>(
	pending: Promise<T>,
	ms: number,
	label: string,
): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			pending,
			new Promise<never>((_, reject) => {
				timer = setTimeout(() => reject(new Error(`${label} deadline`)), ms);
			}),
		]);
	} finally {
		clearTimeout(timer);
	}
}
export async function capture(command: string[], ms: number) {
	const child = Bun.spawn(command, {
		stdout: "pipe",
		stderr: "pipe",
		env: { ...process.env, RUST_BACKTRACE: "1" },
	});
	const readers = [child.stdout.getReader(), child.stderr.getReader()] as const;
	async function drain(reader: (typeof readers)[number]) {
		let size = 0;
		const chunks: Uint8Array[] = [];
		for (;;) {
			const { done, value } = await reader.read();
			if (done) return Buffer.concat(chunks).toString();
			size += value.length;
			check(size <= 2 ** 20, "excessive client output");
			chunks.push(value);
		}
	}
	try {
		const [code, stdout, stderr] = await bounded(
			Promise.all([child.exited, drain(readers[0]), drain(readers[1])]),
			ms,
			"client and pipes",
		);
		return { code, stdout, stderr };
	} catch (error) {
		if (child.exitCode === null) child.kill("SIGKILL");
		await bounded(
			Promise.all([child.exited, ...readers.map((r) => r.cancel())]),
			3000,
			"client reap",
		);
		throw error;
	}
}

type Output = Awaited<ReturnType<typeof capture>>;
export function parseClient({ code, stdout, stderr }: Output, p: Profile) {
	check(
		code === 0 && !/panic|incomplete tasks/i.test(stderr + stdout),
		`client failed: ${code} ${stderr}`,
	);
	const lines = stdout.split(/\r?\n/);
	function one(prefix: string) {
		const found = lines.filter((line) =>
			line.startsWith(`load-client: ${prefix}`),
		);
		check(
			found.length === 1 && found[0] !== undefined,
			`missing or duplicate ${prefix}`,
		);
		return found[0].slice("load-client: ".length + prefix.length);
	}
	function pair(prefix: string) {
		const values = one(prefix).match(/^(\d+) err=(\d+)$/);
		check(values, `invalid ${prefix}`);
		return [Number(values[1]), Number(values[2])] as const;
	}
	check(
		one("PASS") === "" && !stdout.includes("load-client: FAIL"),
		"missing client PASS",
	);
	const config = one("mode=");
	check(
		/^load url=https:\/\/127\.0\.0\.1:\d+ /.test(config) &&
			config.slice(config.indexOf(" sessions=")) ===
				` sessions=${p.sessions} duration=${p.duration}s datagrams/s=${p.dg} streams/s=${p.st} payload_bytes=0 hold_ms=1000 skip_probes=true budgets(session=${p.maxErr}, datagram=0, stream=0)` &&
			one("arrival=") === "uniform tick_hz=64 latency_stamp=false",
		"wrong client shape",
	);
	check(
		one("datagrams received=") === "0 bytes tx=0 rx=0" &&
			/^\d+$/.test(one("skipped ticks=")) &&
			/^expired=\d+ late=\d+ maxLagNs=\d+ maxSubmitNs=\d+$/.test(one("clock ")),
		"incomplete clock or traffic counters",
	);
	const summary = JSON.parse(one("summary "));
	check(
		summary.mode === "load" &&
			summary.observedReconnects === 0 &&
			summary.datagramsReceived === 0 &&
			[
				"datagram-echo",
				"uni-echo",
				"bidi-echo",
				"stream-reset",
				"stop-sending",
			].every((k) => summary.observedOperationCounts[k] === 0),
		"invalid probe evidence",
	);
	const [ok, err] = pair("sessions ok=");
	const [dg, dgErr] = pair("datagrams sent=");
	const [st, stErr] = pair("streams opened=");
	check(
		one("load streams opened=") === String(st),
		"stream accounting mismatch",
	);
	check(!dgErr && !stErr, "client operation errors");
	const refused = stderr.split(/\r?\n/).filter(Boolean);
	check(
		refused.length === err &&
			refused.every(
				(s) =>
					s ===
					"load-client: session connect failed: server rejected WebTransport session request",
			),
		"unattributed refusal",
	);
	return { ok, err, dg, st, dgAttempts: dg + dgErr, stAttempts: st + stErr };
}
interface Counts {
	id: string;
	dg: number;
	uni: number;
	bidi: number;
	liveMs: number;
}
type Gauges = ReturnType<ReturnType<typeof createServer>["metricsSnapshot"]>;
const sum = (values: number[]) => values.reduce((a, b) => a + b, 0);
export function evaluate(
	p: Profile,
	c: ReturnType<typeof parseClient>,
	rows: Counts[],
	m: Partial<Gauges>,
	ids: Set<number>,
) {
	const drops = m.datagramsDroppedRateLimited;
	check(
		typeof drops === "number" &&
			[
				drops,
				...Object.values(c),
				...rows.flatMap((r) => [r.dg, r.uni, r.bidi]),
			].every((v) => Number.isSafeInteger(v) && v >= 0),
		"invalid counts",
	);
	check(
		c.ok + c.err === p.sessions &&
			c.err <= p.maxErr &&
			c.ok === rows.length &&
			new Set(rows.map((r) => r.id)).size === c.ok,
		"session accounting mismatch",
	);
	check(!p.contention || (c.ok === 4 && c.err === 8), "contention admissions");
	check(
		m.rateLimitedCount === c.err + drops &&
			m.limitExceededCount === 0 &&
			m.sessionsClosedOther === c.ok &&
			m.datagramsDropped === drops &&
			(p.flood ? drops > 0 : drops === 0),
		"policy mismatch",
	);
	for (const key of [
		"sessionsActive",
		"streamsActive",
		"handshakesInFlight",
		"queuedBytesGlobal",
		"sessionTasksActive",
		"streamTasksActive",
		"nativeSessionRegistryEntries",
		"nativeTrackedTasks",
		"nativeAsyncOpsPending",
		"nativeRateLimitEntries",
		"sessionsClosedByIdle",
		"sessionsClosedByReap",
		"nativeBidiHandlesLive",
		"nativeUniRecvHandlesLive",
		"nativeUniSendHandlesLive",
		"streamsAbandoned",
	] as const)
		check(m[key] === 0, `retained ${key}`);
	check(
		rows.every(
			(r) =>
				r.id &&
				Number.isFinite(r.liveMs) &&
				r.liveMs >= p.duration * 1000 &&
				r.dg > 0 &&
				r.uni > 0 &&
				r.bidi > 0,
		),
		"starved or short session",
	);
	function operation(
		rate: number,
		submitted: number,
		attempted: number,
		received: number[],
		refused: number,
	) {
		const eligible = c.ok * p.duration * rate,
			scheduled = p.sessions * p.duration * rate;
		const delivered = sum(received);
		check(
			eligible > 0 &&
				attempted >= eligible * 0.95 &&
				attempted <= eligible &&
				attempted === submitted,
			"eligible underdrive or excess",
		);
		check(
			delivered <= submitted - refused &&
				delivered >= (submitted - refused) * 0.95,
			"delivery shortfall or excess",
		);
		return {
			scheduled,
			eligible,
			attempted,
			submitted,
			refused,
			delivered,
			offeredRatio: attempted / scheduled,
			scheduledDelivery: delivered / scheduled,
			submittedDelivery: delivered / submitted,
			jain: delivered ** 2 / (c.ok * sum(received.map((n) => n * n))),
		};
	}
	const dg = operation(
		p.dg,
		c.dg,
		c.dgAttempts,
		rows.map((r) => r.dg),
		drops,
	);
	const st = operation(
		p.st,
		c.st,
		c.stAttempts,
		rows.map((r) => r.uni + r.bidi),
		0,
	);
	check(m.datagramsIn === dg.delivered + drops, "ingress mismatch");
	if (p.integrity)
		check(
			st.delivered === c.st &&
				ids.size === c.st + c.dg &&
				Array.from(ids).every((id) => id <= ids.size),
			"missing payload or FIN",
		);
	return {
		dg,
		st,
		rows,
		completedWithFin: p.integrity ? st.delivered : undefined,
	};
}
export function payload(ids: Set<number>, kind: string, bytes: Uint8Array) {
	const text = new TextDecoder("utf-8", {
		fatal: true,
		ignoreBOM: true,
	}).decode(bytes);
	const id = Number(text.slice(kind.length + 6));
	check(
		Number.isSafeInteger(id) &&
			id > 0 &&
			text === `load:${kind}:${id}` &&
			!ids.has(id),
		"invalid or duplicate payload",
	);
	ids.add(id);
}
async function inspect(s: ServerSession, ids: Set<number>) {
	const counts = { dg: 0, uni: 0, bidi: 0 };
	async function streams(kind: "uni" | "bidi") {
		const reader = (
			kind === "uni"
				? s.incomingUnidirectionalStreams
				: s.incomingBidirectionalStreams
		).getReader();
		try {
			for (;;) {
				const item = await reader.read();
				if (item.done) return;
				const source =
					"readable" in item.value ? item.value.readable : item.value;
				const body = source.getReader();
				const chunks: Uint8Array[] = [];
				let size = 0;
				try {
					for (;;) {
						const part = await body.read();
						if (part.done) break;
						size += part.value.length;
						check(size <= 64, "oversized stream body");
						chunks.push(part.value);
					}
				} finally {
					body.releaseLock();
				}
				payload(ids, kind, Buffer.concat(chunks));
				counts[kind]++;
				// The load client drops its unused bidi receive half (STOP_SENDING 0).
				// Only permit that outcome on the unused reverse direction after FIN.
				if ("writable" in item.value) {
					try {
						await item.value.writable.close();
					} catch (error) {
						const e = error as { code?: string; streamErrorCode?: number };
						if (e.code !== "E_STOP_SENDING" || e.streamErrorCode !== 0)
							throw error;
					}
				}
			}
		} finally {
			reader.releaseLock();
		}
	}
	async function datagrams() {
		for await (const bytes of s.incomingDatagrams()) {
			payload(ids, "datagram", bytes);
			counts.dg++;
		}
	}
	await Promise.all([datagrams(), streams("uni"), streams("bidi")]);
	return counts;
}
type Drain = (ms: number) => Promise<number | null | undefined>;
async function discard(s: ServerSession) {
	const d = s as ServerSession & {
		discardIncomingDatagrams: Drain;
		discardIncomingBidiStreams: Drain;
		discardIncomingUniStreams: Drain;
	};
	// One native count per direction for the whole session, including teardown.
	const [dg, uni, bidi] = await Promise.all([
		d.discardIncomingDatagrams(120000),
		d.discardIncomingUniStreams(120000),
		d.discardIncomingBidiStreams(120000),
	]);
	check(
		dg != null && uni != null && bidi != null,
		"missing native discard counts",
	);
	return { dg, uni, bidi };
}
async function observe(s: ServerSession, ids: Set<number>, integrity: boolean) {
	const start = performance.now();
	const [values, closed] = await Promise.all([
		integrity ? inspect(s, ids) : discard(s),
		s.closed.then((info) => ({ ...info, liveMs: performance.now() - start })),
	]);
	check(
		closed.code === 0 && closed.reason === "load test done",
		"unexpected session close",
	);
	return { id: s.id, ...values, liveMs: closed.liveMs };
}
const root = process.cwd();
const binary =
	root +
	"/target/debug/load-client" +
	(process.platform === "win32" ? ".exe" : "");
export async function runProfile(p: Profile) {
	const ids = new Set<number>();
	const jobs: Promise<Counts>[] = [];
	const server = createServer({
		port: 0,
		tls: { certPem: "", keyPem: "" },
		limits: { maxSessions: Math.min(p.sessions + 50, 5000) },
		rateLimits: p.rateLimits,
		onSession(s) {
			const job = observe(s, ids, !!p.integrity);
			jobs.push(job);
			// A handler may fail before client exit. Preserve the rejected promise for join.
			void job.catch(() => {});
		},
	});
	let output: Output;
	try {
		await Bun.sleep(5000);
		output = await capture(
			[
				binary,
				"--url",
				`https://127.0.0.1:${server.address.port}`,
				"--sessions",
				String(p.sessions),
				"--duration",
				String(p.duration),
				"--datagrams-per-sec",
				String(p.dg),
				"--streams-per-sec",
				String(p.st),
				"--max-session-errors",
				String(p.maxErr),
				"--skip-probes",
			],
			(p.duration + 25) * 1000,
		);
		console.log(JSON.stringify({ profile: p.name, ...output }));
		await Bun.sleep(3000);
		check(
			server.metricsSnapshot().sessionsActive === 0,
			"sessions remained before server shutdown",
		);
	} finally {
		await bounded(server.close(), 10000, "server close");
	}
	const rows = await bounded(Promise.all(jobs), 5000, "server observers");
	const m = server.metricsSnapshot();
	console.log(JSON.stringify({ profile: p.name, rows, m }));
	return evaluate(p, parseClient(output, p), rows, m, ids);
}
if (import.meta.main) {
	await $`CARGO_TARGET_DIR=${root}/target cargo build -p reference --bin load-client`.quiet();
	let failed = 0;
	for (const p of profiles) {
		try {
			console.log(p.name, "PASS", JSON.stringify(await runProfile(p)));
		} catch (error) {
			console.error(p.name, "FAIL", error);
			failed++;
		}
	}
	if (failed) process.exit(1);
	console.log("load-profiles-addon: all profiles PASS");
}
