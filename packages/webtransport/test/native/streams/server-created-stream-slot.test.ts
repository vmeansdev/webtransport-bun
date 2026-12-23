import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import type { Duplex, Writable } from "node:stream";
import {
	createServer,
	type ServerSession,
	type WebTransport,
	WebTransportError,
} from "../../../src/index.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import { openWTWithRetry } from "../../helpers/network.js";

// A stream the server opened releases its slot (session and server
// streamsActive, maxStreamsGlobal) when its session ends, while the
// application still holds it: docs/SPEC.md, "Streams at session end". No
// garbage collection runs here; the held streams stay reachable to the end.

const WAIT_MS = 5_000;
const CAP = 4;
const INSECURE = { tls: { insecureSkipVerify: true } } as const;

type Ending =
	| "client-close"
	| "session-close"
	| "idle-timeout"
	| "server-close";
type Kind = "bidi" | "uni";
type Use = "untouched" | "written";

let cert: GeneratedCert | null;
beforeAll(() => {
	cert = generateCertForNames(["localhost", "127.0.0.1"]);
});
afterAll(() => cert?.cleanup());

function within<T>(p: Promise<T>, label: string): Promise<T> {
	return Promise.race([
		p,
		Bun.sleep(WAIT_MS).then(() => {
			throw new Error(`timed out: ${label}`);
		}),
	]);
}

/** Poll `read` until it equals `want` or the wait runs out; return the last reading. */
async function settles<T>(read: () => T, want: T): Promise<T> {
	const deadline = Date.now() + WAIT_MS;
	let seen = read();
	while (!Bun.deepEquals(seen, want) && Date.now() < deadline) {
		await Bun.sleep(25);
		seen = read();
	}
	return seen;
}

function write(stream: Writable | Duplex): Promise<unknown> {
	return within(
		new Promise((resolve) => {
			stream.write(new Uint8Array([1]), (err) => resolve(err ?? null));
		}),
		"write",
	);
}

function readError(stream: Duplex): Promise<string | undefined> {
	return within(
		new Promise((resolve) => {
			stream.once("error", (err: { code?: string }) => resolve(err.code));
			stream.once("end", () => resolve("end"));
			stream.resume();
		}),
		"read",
	);
}

function open(session: ServerSession, kind: Kind): Promise<Writable | Duplex> {
	return kind === "bidi"
		? session.createBidirectionalStream()
		: session.createUnidirectionalStream();
}

function startServer(idleTimeoutMs?: number) {
	if (!cert) throw new Error("certificate generation failed");
	const sessions: ServerSession[] = [];
	const waiters: ((s: ServerSession) => void)[] = [];
	const server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		limits: {
			maxStreamsGlobal: CAP,
			maxStreamsPerSessionBidi: CAP,
			maxStreamsPerSessionUni: CAP,
			...(idleTimeoutMs ? { idleTimeoutMs, handshakeTimeoutMs: 1000 } : {}),
		},
		onSession: (s) => {
			const waiter = waiters.shift();
			if (waiter) waiter(s);
			else sessions.push(s);
		},
	});
	const connectSession = async (): Promise<{
		client: WebTransport;
		session: ServerSession;
	}> => {
		const arrived = new Promise<ServerSession>((resolve) => {
			const queued = sessions.shift();
			if (queued) resolve(queued);
			else waiters.push(resolve);
		});
		const client = await openWTWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			INSECURE,
		);
		return { client, session: await within(arrived, "server session") };
	};
	return { server, connectSession };
}

async function heldStreamsRelease(ending: Ending, kind: Kind, use: Use) {
	const { server, connectSession } = startServer(
		ending === "idle-timeout" ? 1000 : undefined,
	);
	const clients: WebTransport[] = [];
	try {
		const { client, session } = await connectSession();
		clients.push(client);
		const held: (Writable | Duplex)[] = [];
		for (let i = 0; i < CAP - 1; i++) {
			const stream = await open(session, kind);
			stream.on("error", () => {});
			held.push(stream);
			if (use === "written") expect(await write(stream)).toBeNull();
		}
		expect(session.metricsSnapshot().streamsActive).toBe(CAP - 1);

		if (ending === "client-close")
			client.close({ closeCode: 4001, reason: "client" });
		else if (ending === "session-close")
			session.close({ code: 4002, reason: "server" });
		else if (ending === "server-close") await within(server.close(), "close");
		const info = await within(session.closed, "session.closed");
		if (ending === "idle-timeout")
			expect(
				info,
				"idle timeout resolves to the idle close pair",
			).toMatchObject({ code: 3990, reason: "E_SESSION_IDLE_TIMEOUT" });
		if (ending === "client-close" || ending === "session-close")
			expect(
				info,
				"session close details match the triggering endpoint",
			).toMatchObject(
				ending === "client-close"
					? { code: 4001, reason: "client" }
					: { code: 4002, reason: "server" },
			);

		const released = { server: 0, session: 0 };
		const gauges = () => ({
			server: server.metricsSnapshot().streamsActive,
			session: session.metricsSnapshot().streamsActive,
		});
		expect(await settles(gauges, released)).toEqual(released);

		// The held streams report the session's end, as a client's do: a read
		// or a write fails with E_SESSION_CLOSED and destroys the stream.
		const [first, ...rest] = held;
		if (kind === "bidi")
			expect(await readError(first as Duplex)).toBe("E_SESSION_CLOSED");
		for (const stream of kind === "bidi" ? rest : held) {
			expect(stream.destroyed).toBe(false);
			const err = (
				kind === "bidi" && stream === rest[1]
					? await within(
							new Promise<unknown>((resolve) => {
								stream.end((error?: Error | null) => resolve(error ?? null));
							}),
							"finish",
						)
					: await write(stream)
			) as { code?: string } | null;
			expect(err?.code).toBe("E_SESSION_CLOSED");
		}
		// A held wrapper can remain live until the first failed operation.
		// Destroy may run after the write callback, so allow it to settle.
		expect(
			await settles(() => held.filter((s) => s.destroyed).length, CAP - 1),
		).toBe(CAP - 1);
		if (ending === "server-close") return;

		// A fresh session gets the whole global cap again.
		const fresh = await connectSession();
		clients.push(fresh.client);
		const reopened: (Writable | Duplex)[] = [];
		for (let i = 0; i < CAP; i++)
			reopened.push(await open(fresh.session, kind));
		expect(server.metricsSnapshot().streamsActive).toBe(CAP);
		// The other direction still has all its per-session slots.
		const refusal = await within(
			open(fresh.session, kind === "bidi" ? "uni" : "bidi"),
			"global cap",
		).then(
			(stream) => {
				stream.destroy();
				return null;
			},
			(e) => e,
		);
		expect(refusal, "fifth stream refused solely by global cap").toBeInstanceOf(
			WebTransportError,
		);
		expect(refusal.code).toBe("E_LIMIT_EXCEEDED");
		for (const stream of reopened) stream.destroy();
		expect(held.every((stream) => stream.destroyed)).toBe(true);
	} finally {
		for (const client of clients) client.close();
		await expect(
			within(server.close(), "server close"),
			"server cleanup must complete",
		).resolves.toBeUndefined();
	}
}

describe("server-created streams at session end", () => {
	const endings: Ending[] = [
		"client-close",
		"session-close",
		"idle-timeout",
		"server-close",
	];
	for (const ending of endings) {
		for (const kind of ["bidi", "uni"] as const) {
			for (const use of ["untouched", "written"] as const) {
				it(
					`${ending}: held ${use} ${kind} streams release their slots`,
					() => heldStreamsRelease(ending, kind, use),
					30_000,
				);
			}
		}
	}
});
