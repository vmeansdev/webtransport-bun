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
import { connect, createServer, WebTransport } from "../../src/index.js";
import { generateCertForNames } from "../helpers/certs.js";
import { sleep, withTimeout } from "../helpers/harness.js";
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

/** Run `body` in a child Bun process; resolves once it prints `ready`. */
async function startPeer(name: string, body: string) {
	const script = join(dir, `${name}.ts`);
	const log = join(dir, `${name}.log`);
	writeFileSync(
		script,
		`import * as wt from ${JSON.stringify(LIBRARY)};\n` +
			`const limits = ${JSON.stringify(limits)};\n${body}\n`,
	);
	writeFileSync(log, "");
	const proc = Bun.spawn([process.execPath, script], {
		cwd: dir,
		stdout: Bun.file(log),
		stderr: "inherit",
	});
	const deadline = Date.now() + 10_000;
	let out = readFileSync(log, "utf8");
	while (!out.includes("ready")) {
		if (Date.now() > deadline || proc.exitCode !== null) {
			proc.kill(9);
			throw new Error(`${name} did not start: ${out}`);
		}
		await sleep(20);
		out = readFileSync(log, "utf8");
	}
	return { proc, out };
}

function expectSessionClosed(what: string, err: Loose) {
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

async function expectWritersFailClosed(writers: Writer[], kill: () => void) {
	const blocked = await blockAll(writers);
	kill();
	const outcomes = await Promise.all(blocked.map((p) => settle(p, 10_000)));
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
		const port = Number(/ready (\d+)/.exec(out)?.[1]);
		const url = `https://127.0.0.1:${port}`;
		const tls = { insecureSkipVerify: true };
		const node = await withTimeout(
			connect(url, { tls, limits }),
			WAIT_MS,
			"node connect",
		);
		const w3c = new WebTransport(url, { tls, limits } as Loose);
		try {
			await withTimeout(w3c.ready, WAIT_MS, "w3c ready");
			const streams = {
				nodeBidi: await node.createBidirectionalStream(),
				nodeUni: await node.createUnidirectionalStream(),
				w3cBidi: await w3c.createBidirectionalStream(),
				w3cUni: await w3c.createUnidirectionalStream(),
			};
			await expectWritersFailClosed(
				Object.entries(streams).map(([name, s]) => writerOf(name, s)),
				() => proc.kill(9),
			);
		} finally {
			proc.kill(9);
			node.close();
			w3c.close();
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
		const { proc } = await startPeer(
			"client",
			`const session = await wt.connect("https://127.0.0.1:${server.address.port}", {
	tls: { insecureSkipVerify: true },
	limits,
});
globalThis.keep = session;
setInterval(() => {}, 1000);
console.log("ready");`,
		);
		try {
			await withTimeout(
				(async () => {
					while (sessions.length < 1) await sleep(5);
				})(),
				WAIT_MS,
				"server session",
			);
			const session = sessions[0];
			const streams = {
				serverBidi: await session.createBidirectionalStream(),
				serverUni: await session.createUnidirectionalStream(),
			};
			await expectWritersFailClosed(
				Object.entries(streams).map(([name, s]) => writerOf(name, s)),
				() => proc.kill(9),
			);
		} finally {
			proc.kill(9);
			await withTimeout(server.close(), WAIT_MS, "server close");
		}
	}, 40_000);
});
