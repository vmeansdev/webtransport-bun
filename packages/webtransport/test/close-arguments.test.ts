/**
 * close() validates its argument before touching session state, identically
 * on the server session, the Node-style client session and the W3C facade.
 * A rejected argument must leave the session open and usable; the audit
 * observed a NumberExpected throw that left `closed` hung and the QUIC
 * session alive.
 */

import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import {
	type ClientSession,
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	type ServerSession,
	WebTransport,
} from "../src/index.js";
import type { CloseInfo } from "../src/types.js";
import { generateCertForNames } from "./helpers/certs.js";
import { nextWithTimeout, withTimeout } from "./helpers/harness.js";

const WAIT_MS = 8000;
const MAX_CODE = 0xffff_ffff;

type Pair = {
	call: (info?: Record<string, unknown>) => void;
	roundTrip: () => Promise<void>;
	closerClosed: () => Promise<CloseInfo>;
	peerClosed: () => Promise<CloseInfo>;
	codeKey: "code" | "closeCode";
	// A server session's own `closed` reports the native transport code (256),
	// not the application code it passed; that is unrelated to validation.
	reportsOwnCode: boolean;
	dispose: () => void;
};

const BAD: { label: string; info: (key: string) => Record<string, unknown> }[] =
	[
		{ label: 'code "7"', info: (k) => ({ [k]: "7" }) },
		{ label: "code -1", info: (k) => ({ [k]: -1 }) },
		{ label: "code 1.5", info: (k) => ({ [k]: 1.5 }) },
		{ label: "code NaN", info: (k) => ({ [k]: Number.NaN }) },
		{ label: "code 2**32", info: (k) => ({ [k]: 2 ** 32 }) },
		{ label: "1025-byte reason", info: () => ({ reason: "a".repeat(1025) }) },
		{
			label: "1025-byte multi-byte reason",
			info: () => ({ reason: `${"é".repeat(512)}a` }),
		},
		{ label: "numeric reason", info: () => ({ reason: 42 }) },
	];

describe("close() argument validation", () => {
	let server: ReturnType<typeof createServer>;
	let port: number;
	const queued: ServerSession[] = [];
	const waiters: ((s: ServerSession) => void)[] = [];

	const nextServerSession = (): Promise<ServerSession> =>
		withTimeout(
			new Promise<ServerSession>((resolve) => {
				const q = queued.shift();
				if (q) resolve(q);
				else waiters.push(resolve);
			}),
			WAIT_MS,
			"server session",
		);

	const bounded = <T>(p: Promise<T>, label: string) =>
		withTimeout(p, WAIT_MS, label);

	const echoDatagram = async (
		send: () => Promise<void>,
		peer: ServerSession | ClientSession,
	) => {
		const it = peer.incomingDatagrams()[Symbol.asyncIterator]();
		try {
			await bounded(send(), "send datagram");
			const r = await nextWithTimeout(it, WAIT_MS, "peer datagram");
			expect(r.done).toBe(false);
		} finally {
			await it.return?.();
		}
	};

	const pairs: Record<string, () => Promise<Pair>> = {
		"server session": async () => {
			const client = await bounded(
				connect(`https://127.0.0.1:${port}/x`, {
					tls: { insecureSkipVerify: true },
				}),
				"connect",
			);
			const server = await nextServerSession();
			return {
				call: (i) => server.close(i),
				roundTrip: () =>
					echoDatagram(() => server.sendDatagram(new Uint8Array([1])), client),
				closerClosed: () => server.closed,
				peerClosed: () => client.closed,
				codeKey: "code",
				reportsOwnCode: false,
				dispose: () => client.close(),
			};
		},
		"node client session": async () => {
			const client = await bounded(
				connect(`https://127.0.0.1:${port}/x`, {
					tls: { insecureSkipVerify: true },
				}),
				"connect",
			);
			const server = await nextServerSession();
			return {
				call: (i) => client.close(i),
				roundTrip: () =>
					echoDatagram(() => client.sendDatagram(new Uint8Array([1])), server),
				closerClosed: () => client.closed,
				peerClosed: () => server.closed,
				codeKey: "code",
				reportsOwnCode: true,
				dispose: () => client.close(),
			};
		},
		"W3C facade": async () => {
			const wt = new WebTransport(`https://127.0.0.1:${port}/x`, {
				tls: { insecureSkipVerify: true },
			});
			await bounded(wt.ready, "facade ready");
			const server = await nextServerSession();
			return {
				call: (i) => wt.close(i as never),
				roundTrip: () =>
					echoDatagram(async () => {
						const w = wt.datagrams.createWritable().getWriter();
						try {
							await w.write(new Uint8Array([1]));
						} finally {
							w.releaseLock();
						}
					}, server),
				closerClosed: async () => {
					const c = await wt.closed;
					return { code: c.closeCode ?? 0, reason: c.reason ?? "" };
				},
				peerClosed: () => server.closed,
				codeKey: "closeCode",
				reportsOwnCode: true,
				dispose: () => wt.close(),
			};
		},
	};

	const serverPair = () =>
		pairs["server session"]?.() ?? Promise.reject(new Error("no pair"));

	beforeAll(() => {
		const cert = generateCertForNames(["localhost", "127.0.0.1"]);
		if (!cert) throw new Error("certificate generation failed");
		server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: (s) => {
				const w = waiters.shift();
				if (w) w(s);
				else queued.push(s);
			},
		});
		port = server.address.port;
	});
	afterAll(async () => {
		await server.close();
	});

	for (const [surface, make] of Object.entries(pairs)) {
		describe(surface, () => {
			for (const bad of BAD) {
				it(`rejects ${bad.label} synchronously and stays open`, async () => {
					const p = await make();
					try {
						let thrown: unknown;
						try {
							p.call(bad.info(p.codeKey));
						} catch (err) {
							thrown = err;
						}
						expect(thrown).toBeDefined();
						expect((thrown as { code?: string }).code).toBe(E_INVALID_ARGUMENT);
						await p.roundTrip();
						p.call({ [p.codeKey]: 7, reason: "bye" });
						const [mine, theirs] = await Promise.all([
							bounded(p.closerClosed(), "closer closed"),
							bounded(p.peerClosed(), "peer closed"),
						]);
						if (p.reportsOwnCode) expect(mine.code).toBe(7);
						expect(theirs.code).toBe(7);
						expect(theirs.reason).toBe("bye");
					} finally {
						p.dispose();
					}
				});
			}

			it("accepts boundary values and delivers them intact", async () => {
				const multibyte = `${"é".repeat(511)}ab`; // 1024 bytes
				expect(new TextEncoder().encode(multibyte).length).toBe(1024);
				const cases: [number, string][] = [
					[0, ""],
					[MAX_CODE, multibyte],
					[0, "😀".repeat(256)],
				];
				for (const [code, reason] of cases) {
					const p = await make();
					try {
						p.call({ [p.codeKey]: code, reason });
						const [mine, theirs] = await Promise.all([
							bounded(p.closerClosed(), "closer closed"),
							bounded(p.peerClosed(), "peer closed"),
						]);
						if (p.reportsOwnCode) expect(mine.code).toBe(code);
						expect(mine.reason).toBe(reason);
						expect(theirs.code).toBe(code);
						expect(theirs.reason).toBe(reason);
					} finally {
						p.dispose();
					}
				}
			});

			it("treats missing, undefined and empty info as valid and is idempotent", async () => {
				for (const info of [undefined, {}] as const) {
					const p = await make();
					try {
						p.call(info);
						p.call(info);
						p.call({ [p.codeKey]: 5, reason: "late" });
						const [mine, theirs] = await Promise.all([
							bounded(p.closerClosed(), "closer closed"),
							bounded(p.peerClosed(), "peer closed"),
						]);
						if (p.reportsOwnCode) expect(mine.code).toBe(0);
						expect(theirs.code).toBe(0);
					} finally {
						p.dispose();
					}
				}
			});
		});
	}

	it("returns sessionsActive to 0 after a valid close following rejected ones", async () => {
		const p = await serverPair();
		try {
			expect(() => p.call({ code: "7" })).toThrow();
			expect(server.metricsSnapshot().sessionsActive).toBeGreaterThanOrEqual(1);
			p.call({ code: 7, reason: "bye" });
			await bounded(p.closerClosed(), "closer closed");
			const deadline = Date.now() + WAIT_MS;
			while (
				server.metricsSnapshot().sessionsActive !== 0 &&
				Date.now() < deadline
			)
				await Bun.sleep(25);
			expect(server.metricsSnapshot().sessionsActive).toBe(0);
		} finally {
			p.dispose();
		}
	});
});
