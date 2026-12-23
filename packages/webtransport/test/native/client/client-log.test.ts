import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import {
	__TESTING__,
	type ClientSession,
	connect,
	createServer,
	E_LIMIT_EXCEEDED,
	E_TLS,
	type LogEvent,
	type ServerSession,
	type WebTransportServer,
} from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { childResult, runChild } from "../../helpers/child.js";
import {
	nextWithTimeout,
	waitFor,
	withTimeout,
} from "../../helpers/harness.js";

const INSECURE = { tls: { insecureSkipVerify: true } } as const;
const WAIT_MS = 5000;

const cert = generateCertForNames(["localhost", "127.0.0.1"]);
if (!cert) throw new Error("openssl is required for the client log tests");

let server: WebTransportServer;
let limitedServer: WebTransportServer;

async function echoOneDatagram(session: ServerSession): Promise<void> {
	const it = session.incomingDatagrams()[Symbol.asyncIterator]();
	const next = await nextWithTimeout(it, WAIT_MS, "server datagram").catch(
		() => undefined,
	);
	if (next && !next.done) await session.sendDatagram(next.value);
}

beforeAll(() => {
	server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: (s) => {
			void echoOneDatagram(s);
		},
	});
	limitedServer = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits: { maxSessions: 1 },
		onSession: () => {},
	});
});

afterAll(async () => {
	await withTimeout(server.close(), WAIT_MS, "server close");
	await withTimeout(limitedServer.close(), WAIT_MS, "limited server close");
	cert.cleanup();
});

const url = (s: WebTransportServer) => `https://127.0.0.1:${s.address.port}/`;

/** Native events only: the insecureSkipVerify warning comes from TypeScript. */
function collector() {
	const events: LogEvent[] = [];
	const log = (e: LogEvent) => {
		if (!e.msg.includes("insecureSkipVerify")) events.push(e);
	};
	return { events, log };
}

function waitForEvent(
	events: LogEvent[],
	match: (e: LogEvent) => boolean,
	label: string,
): Promise<LogEvent[]> {
	return waitFor(
		() => events,
		(es) => es.some(match),
		WAIT_MS,
		25,
		label,
	);
}

function closeQuietly(session: ClientSession | undefined): void {
	try {
		session?.close();
	} catch {}
}

describe("native client log events", () => {
	it("logs a handshake failure with E_TLS and nothing about the peer without debug", async () => {
		const { events, log } = collector();
		await expect(connect(url(server), { log })).rejects.toMatchObject({
			code: E_TLS,
		});
		await waitForEvent(
			events,
			(e) => e.msg === "connect failed: E_TLS",
			"E_TLS event",
		);
		const failure = events.find((e) => e.msg === "connect failed: E_TLS");
		expect(failure?.level).toBe("warn");
		for (const e of events) {
			expect(e.sessionId).toBeUndefined();
			expect(e.peerIp).toBeUndefined();
			expect(e.peerPort).toBeUndefined();
			expect(e.msg).not.toContain("127.0.0.1");
			expect(e.msg).not.toContain(String(server.address.port));
		}
	}, 15_000);

	it("with debug, the handshake failure names the server and keeps the error", async () => {
		const events: LogEvent[] = [];
		const log = (event: LogEvent) => {
			events.push(event);
		};
		const rejected = await connect(
			`${url(server)}privatePath37?token=hiddenValue51`,
			{ log, debug: true },
		).then(
			(session) => {
				session.close();
				throw Error("unexpected TLS success");
			},
			(error: unknown) => error,
		);
		expect(rejected).toMatchObject({ code: E_TLS });
		if (!(rejected instanceof Error)) throw Error("expected TLS rejection");
		await waitForEvent(
			events,
			(e) => e.msg.startsWith("connect failed to "),
			"debug E_TLS event",
		);
		expect(events, "one TLS failure event").toHaveLength(1);
		const failure = events[0]!;
		expect(failure.msg, "query value redacted").not.toContain("hiddenValue51");
		expect(failure.msg, "path value redacted").not.toContain("privatePath37");
		expect(failure.msg, "debug retains complete failure").toBe(
			`connect failed to 127.0.0.1:${server.address.port}: ${rejected.message}`,
		);
		expect(failure.level).toBe("warn");
		const allowed = new Set<PropertyKey>([
			"level",
			"msg",
			"sessionId",
			"peerIp",
			"peerPort",
		]);
		expect(
			Reflect.ownKeys(failure).filter((k) => !allowed.has(k)),
			"failure event field allowlist",
		).toEqual([]);
		expect(failure.peerIp).toBeUndefined();
		expect(failure.peerPort).toBeUndefined();
		expect(failure.sessionId).toBeUndefined();
	}, 15_000);

	it("logs a connect refused at the server's maxSessions with E_LIMIT_EXCEEDED", async () => {
		const first = await connect(url(limitedServer), INSECURE);
		try {
			await waitFor(
				() => limitedServer.metricsSnapshot().sessionsActive,
				(n) => n === 1,
				WAIT_MS,
				25,
				"first session admitted",
			);
			const { events, log } = collector();
			await expect(
				connect(url(limitedServer), { ...INSECURE, log }),
			).rejects.toMatchObject({ code: E_LIMIT_EXCEEDED });
			await waitForEvent(
				events,
				(e) => e.msg.includes("E_LIMIT_EXCEEDED"),
				"E_LIMIT_EXCEEDED event",
			);
			expect(
				events.find((e) => e.msg.includes("E_LIMIT_EXCEEDED"))?.level,
			).toBe("warn");
		} finally {
			closeQuietly(first);
		}
	}, 15_000);

	it("logs a local stream-cap refusal once per session, redacted without debug", async () => {
		for (const debug of [false, true]) {
			const { events, log } = collector();
			const session = await connect(url(server), {
				...INSECURE,
				log,
				debug,
				limits: { maxStreamsPerSessionUni: 1 },
			});
			try {
				await session.createUnidirectionalStream();
				for (let i = 0; i < 5; i++) {
					await expect(
						session.createUnidirectionalStream(),
					).rejects.toMatchObject({ code: E_LIMIT_EXCEEDED });
				}
				const isCap = (e: LogEvent) =>
					e.msg ===
					"limit exceeded: maxStreamsPerSessionUni (E_LIMIT_EXCEEDED)";
				await waitForEvent(events, isCap, "stream cap event");
				// Past the 10 ms batch window: a repeat would have arrived by now.
				await Bun.sleep(100);
				const cap = events.filter(isCap);
				expect(cap).toHaveLength(1);
				if (debug) {
					expect(cap[0]?.sessionId).toBe(session.id);
					expect(cap[0]?.peerIp).toBe("127.0.0.1");
					expect(cap[0]?.peerPort).toBe(server.address.port);
				} else {
					expect(cap[0]?.sessionId).toBeUndefined();
					expect(cap[0]?.peerIp).toBeUndefined();
					expect(cap[0]?.peerPort).toBeUndefined();
				}
			} finally {
				closeQuietly(session);
			}
		}
	}, 20_000);

	it("logs a session that idled out", async () => {
		const { events, log } = collector();
		const session = await connect(url(server), {
			...INSECURE,
			log,
			limits: { idleTimeoutMs: 1000, keepAliveIntervalMs: 0 },
		});
		try {
			await withTimeout(session.closed, WAIT_MS, "idle close");
			await waitForEvent(
				events,
				(e) =>
					e.level === "info" &&
					e.msg === "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)",
				"idle timeout event",
			);
		} finally {
			closeQuietly(session);
		}
	}, 15_000);

	it("a throwing log callback breaks neither the connect nor the session", async () => {
		let calls = 0;
		const log = () => {
			calls++;
			throw new Error("callback bug");
		};
		const session = await connect(url(server), {
			...INSECURE,
			log,
			limits: { maxStreamsPerSessionUni: 1 },
		});
		try {
			await session.createUnidirectionalStream();
			await expect(session.createUnidirectionalStream()).rejects.toMatchObject({
				code: E_LIMIT_EXCEEDED,
			});
			await waitFor(
				() => calls,
				(n) => n >= 2,
				WAIT_MS,
				25,
				"callback ran",
			);
			await session.sendDatagram(new Uint8Array([7]));
			const it = session.incomingDatagrams()[Symbol.asyncIterator]();
			const echoed = await nextWithTimeout(it, WAIT_MS, "echo");
			expect(echoed.done).toBe(false);
			expect(Array.from(echoed.value ?? [])).toEqual([7]);
		} finally {
			closeQuietly(session);
		}
	}, 15_000);

	it("starts no native log task without a log callback and ends the one it starts", async () => {
		const live = (): number =>
			__TESTING__.nativeEventBatchersLiveForTests() ?? Number.NaN;
		// Earlier tests' sessions may still be ending: settle first.
		let previous = Number.NaN;
		const baseline = await waitFor(
			async () => {
				const before = previous;
				await Bun.sleep(100);
				previous = live();
				return before === previous ? previous : Number.NaN;
			},
			Number.isFinite,
			WAIT_MS,
			0,
			"batcher count settled",
		);

		const quiet = await connect(url(server), INSECURE);
		expect(live()).toBe(baseline);
		quiet.close();

		const { log } = collector();
		const logged = await connect(url(server), { ...INSECURE, log });
		expect(live()).toBe(baseline + 1);
		logged.close();
		await waitFor(live, (n) => n === baseline, WAIT_MS, 25, "batcher ended");

		const failed = collector();
		await expect(
			connect(url(server), { log: failed.log }),
		).rejects.toMatchObject({ code: E_TLS });
		await waitFor(live, (n) => n === baseline, WAIT_MS, 25, "failed connect");
	}, 20_000);
});

describe("a logging client process exits on its own", () => {
	const CHILD = (insecure: boolean) => `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});
const { connect } = await import(PUBLIC_MODULE);
const events = [];
const log = (e) => events.push(e.msg);
const within = (p, ms, label) =>
	Promise.race([p, Bun.sleep(ms).then(() => { throw new Error("timeout: " + label); })]);
const url = process.env.CLIENT_LOG_URL;
let outcome;
try {
	const session = await within(
		connect(url, { log${insecure ? ", tls: { insecureSkipVerify: true }" : ""} }),
		5000,
		"connect",
	);
	await session.sendDatagram(new Uint8Array([1, 2, 3]));
	const it = session.incomingDatagrams()[Symbol.asyncIterator]();
	const echoed = await within(childWait.nextWithTimeout(it, 30000, "child pull"), 5000, "echo");
	session.close();
	await within(session.closed, 5000, "closed");
	outcome = { echoed: Array.from(echoed.value ?? []) };
} catch (err) {
	outcome = { code: err?.code };
	const deadline = Date.now() + 5000;
	while (!events.some((m) => m.includes("E_TLS")) && Date.now() < deadline)
		await Bun.sleep(10);
}
report({ ...outcome, events: events.filter((m) => !m.includes("insecureSkipVerify")) });
`;

	it("after a successful connect, a datagram round trip and a close", async () => {
		const run = await runChild(
			CHILD(true),
			{ CLIENT_LOG_URL: url(server) },
			20_000,
		);
		expect(childResult(run)).toEqual({ echoed: [1, 2, 3], events: [] });
	}, 30_000);

	it("after a failed connect", async () => {
		const run = await runChild(
			CHILD(false),
			{ CLIENT_LOG_URL: url(server) },
			20_000,
		);
		expect(childResult(run)).toEqual({
			code: E_TLS,
			events: ["connect failed: E_TLS"],
		});
	}, 30_000);
});

it("routes the insecure warning once to the configured callback", async () => {
	const events: LogEvent[] = [];
	const client = await connect(url(server), {
		...INSECURE,
		log: (event) => events.push(event),
	});
	try {
		expect(
			events.filter((event) => event.msg.includes("tls.insecureSkipVerify")),
		).toEqual([
			{
				level: "warn",
				msg: "tls.insecureSkipVerify is enabled — dev only, never use in production",
			},
		]);
	} finally {
		client.close();
	}
});

it("refuses a negative QPACK table size before dialing", async () => {
	await expect(
		connect(url(server), { qpackMaxTableCapacity: -1 }),
	).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
});

it("a caller omitting options reaches TLS verification", async () => {
	await expect(connect(url(server))).rejects.toMatchObject({ code: "E_TLS" });
});
