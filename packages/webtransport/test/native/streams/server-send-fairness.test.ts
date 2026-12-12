/**
 * Stream writes of several sessions of one native server share its global
 * send half fairly: the scaled copy of the gated cross-session run
 * (tools/bench/stream-fairness-server.ts) for the default suite. Small byte
 * caps and a short backpressureTimeoutMs stand in for a slow path; every
 * client reads through its own pacer, so no reader stalls unless the case
 * says so, and no wall-clock throttle sits on the path.
 *
 * Two supplier sessions (or one and a stalled session) keep the global send
 * half full with fresh 16 KiB writes for longer than the timeout; three more
 * sessions, read quickly, write two 64 KiB writes each and must not be starved
 * by them. Each case asserts that no write of a non-stalled session fails, and
 * that the server's queued bytes return to 0 once it is closed.
 *
 * Cases the current code is known to fail are test.todo, named with the
 * phase of the native send-admission series expected to turn them green.
 */
import { describe, expect, test } from "bun:test";
import type { Writable } from "node:stream";
import {
	connect,
	createServer,
	type ServerSession,
	WebTransport,
} from "../../../src/index.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import { readWithTimeout, sleep, withTimeout } from "../../helpers/harness.js";

const KiB = 1024;
const WAIT_MS = 5000;
const TIMEOUT_MS = 1000;
/** Writes settle by their own timeout; this only bounds a hung one. */
const SETTLE_MS = 15_000;
const SUPPLY_MS = 2500;
const PARK_AT_MS = 300;
/** Send halves: 32 KiB per stream, 128 KiB per session, 192 KiB global, so
 * two suppliers (or one and a stalled session) more than fill the global
 * half. */
const SERVER = {
	maxQueuedBytesPerStream: 32 * KiB,
	maxQueuedBytesPerSession: 256 * KiB,
	maxQueuedBytesGlobal: 384 * KiB,
	backpressureTimeoutMs: TIMEOUT_MS,
};
/** The readers: small windows keep the bytes below the server's line few. */
const CLIENT = {
	maxQueuedBytesPerStream: 16 * KiB,
	maxQueuedBytesPerSession: 64 * KiB,
};
/** A supplier's reader drains slower than it writes; a parked session's
 * reader is quick. With 19 writers of 16 KiB and 3.5 MiB/s read in total a
 * step reaches each within about 90 ms, far inside TIMEOUT_MS. */
const SUPPLY_RATE = 256 * KiB;
const PARKED_RATE = 1024 * KiB;

type Role = "supply" | "parked" | "stalled";

function nodeWrite(stream: Writable, bytes: Uint8Array) {
	return withTimeout(
		new Promise<string | null>((done) =>
			stream.write(bytes, (error) =>
				done(error ? ((error as { code?: string }).code ?? "unknown") : null),
			),
		),
		SETTLE_MS,
		"server write",
	);
}

/** Reads every incoming stream of `client` through one pacer of `rate`
 * bytes/s; records any read that fails. */
function pacedReader(client: WebTransport, rate: number) {
	const errors: (string | null)[] = [];
	let free = 0;
	let open = true;
	const readOne = async (readable: ReadableStream<Uint8Array>) => {
		const reader = readable.getReader();
		try {
			while (open) {
				const chunk = await readWithTimeout(reader, SETTLE_MS, "paced read");
				if (chunk.done) return;
				const now = performance.now();
				free = Math.max(free, now) + (chunk.value.length / rate) * 1000;
				if (free - now >= 1) await sleep(free - now);
			}
		} catch (error) {
			if (open) errors.push((error as { code?: string }).code ?? null);
		}
	};
	const incoming = client.incomingUnidirectionalStreams.getReader();
	const accepting = (async () => {
		while (open) {
			const next = await readWithTimeout(incoming, SETTLE_MS, "accept").catch(
				() => ({ done: true as const, value: undefined }),
			);
			if (next.done) return;
			void readOne(next.value);
		}
	})();
	return {
		errors,
		async stop() {
			open = false;
			await incoming.cancel().catch(() => {});
			await withTimeout(accepting, WAIT_MS, "accept loop").catch(() => {});
		},
	};
}

async function startServer(roles: Role[], cert: GeneratedCert) {
	const sessions: ServerSession[] = [];
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits: SERVER,
		onSession: (s) => void sessions.push(s),
	});
	const clients: WebTransport[] = [];
	const readers: ReturnType<typeof pacedReader>[] = [];
	for (const role of roles) {
		const before = sessions.length;
		const root = await withTimeout(
			connect(`https://127.0.0.1:${server.address.port}`, {
				tls: { insecureSkipVerify: true },
				limits: CLIENT,
			}),
			WAIT_MS,
			"connect",
		);
		const client = new WebTransport(root);
		clients.push(client);
		await withTimeout(client.ready, WAIT_MS, "client ready");
		for (let i = 0; i < 500 && sessions.length === before; i++) await sleep(10);
		if (sessions.length === before) throw new Error("no server session");
		if (role !== "stalled") {
			readers.push(
				pacedReader(client, role === "supply" ? SUPPLY_RATE : PARKED_RATE),
			);
		}
	}
	return {
		server,
		sessions,
		readErrors: () => readers.flatMap((r) => r.errors),
		async close() {
			for (const r of readers) await r.stop();
			for (const c of clients) {
				try {
					c.close();
				} catch {}
			}
			await withTimeout(server.close(), WAIT_MS, "server close");
		},
	};
}

/** Fills the stalled session's send half to within 8 KiB with writes that
 * never wait; its peer reads nothing, so the bytes stay for the whole case.
 * Returns streams opened before that: opening one once the peer's
 * connection window is full would wait for good. */
async function pin(
	session: ServerSession,
	queued: () => number,
	spares: number,
) {
	const target = SERVER.maxQueuedBytesPerSession / 2 - 8 * KiB;
	const streams = await Promise.all(
		Array.from({ length: 8 + spares }, () =>
			session.createUnidirectionalStream(),
		),
	);
	for (const stream of streams) stream.on("error", () => {});
	let i = 0;
	for (let settle = 0; settle < 4; settle++) {
		while (queued() + 16 * KiB <= target && i < 256) {
			const code = await nodeWrite(
				streams[i++ % 8] as Writable,
				new Uint8Array(16 * KiB),
			);
			if (code) throw new Error(`pinning failed: ${code}`);
		}
		await sleep(100);
	}
	return streams.slice(8);
}

async function run(roles: Role[], cert: GeneratedCert) {
	const rig = await startServer(roles, cert);
	const queued = () => rig.server.metricsSnapshot().queuedBytesGlobal;
	const failed: (string | null)[] = [];
	let afterClose = -1;
	try {
		const stalledAt = roles.indexOf("stalled");
		const spares =
			stalledAt < 0
				? []
				: await pin(rig.sessions[stalledAt] as ServerSession, queued, 3);
		const start = performance.now();
		const writes = async (stream: Writable, sizes: () => number | null) => {
			stream.on("error", () => {});
			for (let size = sizes(); size !== null; size = sizes()) {
				const code = await nodeWrite(stream, new Uint8Array(size));
				if (code) {
					failed.push(code);
					return;
				}
			}
			stream.end();
		};
		const open = (at: number) =>
			(rig.sessions[at] as ServerSession).createUnidirectionalStream();
		const supply = () =>
			performance.now() - start < SUPPLY_MS ? 16 * KiB : null;
		const work: Promise<void>[] = [];
		for (const [at, role] of roles.entries()) {
			if (role === "supply") {
				for (let s = 0; s < 8; s++) {
					work.push(open(at).then((w) => writes(w, supply)));
				}
			}
			if (role === "stalled") {
				work.push(
					(async () => {
						// Each waits on the stalled session's own full half until it
						// times out with nothing admitted, so no reset frees the pin.
						for (const spare of spares) {
							if (performance.now() - start >= SUPPLY_MS) return;
							await nodeWrite(spare, new Uint8Array(16 * KiB));
						}
					})(),
				);
			}
		}
		await sleep(PARK_AT_MS);
		for (const [at, role] of roles.entries()) {
			if (role !== "parked") continue;
			const sizes = [64 * KiB, 64 * KiB];
			work.push(open(at).then((w) => writes(w, () => sizes.shift() ?? null)));
		}
		await withTimeout(Promise.all(work), SETTLE_MS * 2, "writes");
	} finally {
		const readErrors = rig.readErrors();
		await rig.close();
		afterClose = queued();
		if (readErrors.length) failed.push(...readErrors.map((e) => `read ${e}`));
	}
	return { failed, queuedAfterClose: afterClose };
}

const SUPPLIERS: Role[] = ["supply", "supply", "parked", "parked", "parked"];
const STALLED: Role[] = ["stalled", "supply", "parked", "parked", "parked"];

const CASES: { name: string; roles: Role[]; todo?: string }[] = [
	{
		name: "three sessions' writes complete while two sessions keep the global send half full",
		roles: SUPPLIERS,
		todo: "phase 2.2",
	},
	{
		name: "a session whose peer reads nothing delays no other session",
		roles: STALLED,
		todo: "phase 2.2",
	},
];

describe("sessions of one native server share the global send half", () => {
	for (const c of CASES) {
		const fn = async () => {
			const cert = generateCertForNames(["localhost", "127.0.0.1"]);
			if (!cert) throw new Error("certificate generation failed");
			try {
				expect(await run(c.roles, cert)).toEqual({
					failed: [],
					queuedAfterClose: 0,
				});
			} finally {
				cert.cleanup();
			}
		};
		if (c.todo) test.todo(`${c.name} [${c.todo}]`, fn, 60_000);
		else test(c.name, fn, 60_000);
	}
});
