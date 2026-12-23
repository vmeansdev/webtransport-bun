/**
 * A native write blocked on flow control when a native peer's process dies
 * rejects with E_SESSION_CLOSED once the idle timeout ends the connection,
 * on the client's writers when the server dies and on the server's when the
 * client dies, and a later write fails the same way. The peer runs in a child
 * process that is killed, so nothing closes the connection on the wire.
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	connect,
	createServer,
	WebTransport,
	WebTransportError,
} from "../../src/index.js";
import { generateCertForNames } from "../helpers/certs.js";
import { waitFor, withTimeout } from "../helpers/harness.js";
import {
	blockAll,
	type Loose,
	settle,
	type Writer,
	writerOf,
} from "../helpers/session-end-writers.js";

const LIBRARY = join(import.meta.dir, "..", "..", "src", "index.ts");
const SESSION_GONE = "386759528";
const WAIT_MS = 5000;
const limits = {
	idleTimeoutMs: 2000,
	handshakeTimeoutMs: 2000,
	backpressureTimeoutMs: 30_000,
};

const cert = generateCertForNames(["localhost", "127.0.0.1"]);
let dir = "";

beforeAll(() => {
	if (!cert) throw new Error("openssl is required to make a test cert");
	dir = mkdtempSync(join(tmpdir(), "wt-conn-loss-"));
	writeFileSync(join(dir, "cert.pem"), cert.certPem);
	writeFileSync(join(dir, "key.pem"), cert.keyPem);
});
afterAll(() => {
	cert?.cleanup();
	rmSync(dir, { recursive: true, force: true });
});

type Peer = Pick<Bun.Subprocess, "exitCode" | "signalCode" | "exited" | "kill">;

function alive(peer: Peer) {
	return peer.exitCode === null && peer.signalCode === null;
}

async function stopPeer(peer: Peer) {
	if (alive(peer)) peer.kill(9);
	await withTimeout(peer.exited, WAIT_MS, "reap connection loss peer");
}

/** Run `body` in a child Bun process; resolves once it prints `ready`. */
async function startPeer(name: string, body: string) {
	const script = join(dir, `${name}.ts`);
	const log = join(dir, `${name}.log`);
	writeFileSync(
		script,
		`import * as wt from ${JSON.stringify(LIBRARY)};\n` +
			`setTimeout(() => process.exit(91), 40_000).unref();\nconst limits = ${JSON.stringify(limits)};\n${body}\n`,
	);
	writeFileSync(log, "");
	const proc = Bun.spawn([process.execPath, script], {
		cwd: dir,
		stdout: Bun.file(log),
		stderr: "inherit",
	});
	try {
		const out = await waitFor(
			() => {
				if (!alive(proc)) throw new Error(`${name} exited during startup`);
				return readFileSync(log, "utf8");
			},
			(text) =>
				(name === "server" ? /^ready [1-9]\d*$/m : /^ready$/m).test(text),
			10000,
			20,
			`${name} did not start`,
		);
		return { proc, out };
	} catch (error) {
		await stopPeer(proc);
		throw error;
	}
}

function expectSessionClosed(what: string, err: Loose) {
	expect(err, `${what} must reject with WebTransportError`).toBeInstanceOf(
		WebTransportError,
	);
	const seen = {
		what,
		settled: err?.resolved ? "resolved" : err?.pending ? "pending" : "rejected",
		code: err?.code,
		source: err?.source,
		sec: err?.streamErrorCode,
	};
	expect(seen).toMatchObject({
		what,
		settled: "rejected",
		code: "E_SESSION_CLOSED",
		source: "session",
		sec: null,
	});
	expect(err?.message).toEqual(expect.stringMatching(/\S/));
	expect(err?.message).not.toContain(SESSION_GONE);
}

async function expectWritersFailClosed(writers: Writer[], peer: Peer) {
	const blocked = await blockAll(writers);
	expect(alive(peer), "peer must remain alive until the writers block").toBe(
		true,
	);
	// Start the existing 10 s settlement budget at kill, not after reaping.
	const [outcomes] = await Promise.all([
		Promise.all(blocked.map((p) => settle(p, 10_000))),
		stopPeer(peer),
	]);
	for (const [i, w] of writers.entries()) {
		expectSessionClosed(`${w.name}: blocked write`, outcomes[i]);
		const later = w.write(Uint8Array.of(9));
		later.catch(() => {});
		expectSessionClosed(`${w.name}: later write`, await settle(later, WAIT_MS));
	}
}

describe("a native write blocked when the native peer's process dies", () => {
	test("the server dies: the client's writers fail with E_SESSION_CLOSED", async () => {
		const { proc, out } = await startPeer(
			"server",
			`const sessions = [];
const server = wt.createServer({
	host: "127.0.0.1",
	port: 0,
	tls: { certPem: await Bun.file("cert.pem").text(), keyPem: await Bun.file("key.pem").text() },
	limits,
	onSession: (s) => void sessions.push(s),
});
globalThis.keep = { server, sessions };
console.log("ready " + server.address.port);`,
		);
		let node: Awaited<ReturnType<typeof connect>> | undefined;
		let w3c: WebTransport | undefined;
		try {
			const port = Number(/ready (\d+)/.exec(out)?.[1]);
			const url = `https://127.0.0.1:${port}`;
			const tls = { insecureSkipVerify: true };
			node = await withTimeout(
				connect(url, { tls, limits }),
				WAIT_MS,
				"node connect",
			);
			w3c = new WebTransport(url, { tls, limits } as Loose);
			await withTimeout(w3c.ready, WAIT_MS, "w3c ready");
			const streams = {
				nodeBidi: await node.createBidirectionalStream(),
				nodeUni: await node.createUnidirectionalStream(),
				w3cBidi: await w3c.createBidirectionalStream(),
				w3cUni: await w3c.createUnidirectionalStream(),
			};
			await expectWritersFailClosed(
				Object.entries(streams).map(([name, s]) => writerOf(name, s)),
				proc,
			);
		} finally {
			try {
				node?.close();
				w3c?.close();
			} finally {
				await stopPeer(proc);
			}
		}
	}, 40_000);

	test("the client dies: the server's writers fail with E_SESSION_CLOSED", async () => {
		const sessions: Loose[] = [];
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: cert?.certPem ?? "", keyPem: cert?.keyPem ?? "" },
			limits,
			onSession: (s) => void sessions.push(s),
		});
		let proc: Peer | undefined;
		try {
			({ proc } = await startPeer(
				"client",
				`const session = await wt.connect("https://127.0.0.1:${server.address.port}", {
	tls: { insecureSkipVerify: true },
	limits,
});
globalThis.keep = session;
setInterval(() => {}, 1000);
console.log("ready");`,
			));
			await waitFor(
				() => sessions.length,
				(length) => length >= 1,
				WAIT_MS,
				5,
				"server session",
			);
			const session = sessions[0];
			const streams = {
				serverBidi: await session.createBidirectionalStream(),
				serverUni: await session.createUnidirectionalStream(),
			};
			await expectWritersFailClosed(
				Object.entries(streams).map(([name, s]) => writerOf(name, s)),
				proc,
			);
		} finally {
			try {
				if (proc) await stopPeer(proc);
			} finally {
				await withTimeout(server.close(), WAIT_MS, "server close");
			}
		}
	}, 40_000);
});
