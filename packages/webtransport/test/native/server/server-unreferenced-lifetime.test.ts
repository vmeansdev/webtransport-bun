/**
 * A listening server must stay up until close(), even when the app keeps no
 * reference to the returned object: the Getting Started sample is a
 * module-level `const server = createServer(...)` that nothing else touches.
 * Once closed, the server must not keep the process alive.
 */

import { describe, expect, it } from "bun:test";
import { fileURLToPath } from "node:url";
import { connect, createServer, E_INTERNAL } from "../../../src/index.js";
import { liveServerCountForTests } from "../../../src/native/server/server.js";
import { runChild } from "../../helpers/child.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";

const INDEX_URL = new URL("../../../src/index.ts", import.meta.url).href;
const REPO_ROOT = fileURLToPath(new URL("../../../../..", import.meta.url));

const LISTEN = `createServer({
	port: 0,
	host: "127.0.0.1",
	tls: { certPem: "", keyPem: "" },
	onSession: () => {},
})`;

function spawnChild(body: string) {
	const script = `const { createServer } = await import(${JSON.stringify(INDEX_URL)});\n${body}`;
	return Bun.spawn([process.execPath, "-e", script], {
		cwd: REPO_ROOT,
		env: {
			...process.env,
			WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
		},
		stdout: "pipe",
		stderr: "pipe",
	});
}

async function readPort(stdout: ReadableStream<Uint8Array>): Promise<number> {
	const reader = stdout.getReader();
	const decoder = new TextDecoder();
	let text = "";
	try {
		const deadline = Date.now() + 15_000;
		while (Date.now() < deadline) {
			const match = /^PORT (\d+)\r?\n/m.exec(text);
			if (match) return Number(match[1]);
			const chunk = await readWithTimeout(
				reader,
				Math.max(1, deadline - Date.now()),
				"child port line",
			);
			if (chunk.done) break;
			text += decoder.decode(chunk.value);
		}
	} finally {
		reader.releaseLock();
	}
	throw new Error(`child printed no port: ${JSON.stringify(text)}`);
}

async function dial(port: number): Promise<string> {
	try {
		const session = await connect(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
			limits: { handshakeTimeoutMs: 3000 },
		});
		session.close();
		return "connected";
	} catch (err) {
		return String((err as { code?: string }).code ?? err);
	}
}

// A deliberately unreachable server cannot be closed in-process. Use an
// interactive child so its listener and event-loop reference die with it.
async function withListener(
	body: string,
	check: (port: number, child: ReturnType<typeof spawnChild>) => Promise<void>,
) {
	const child = spawnChild(body);
	const stderr = new Response(child.stderr).text();
	try {
		const port = await readPort(child.stdout);
		await check(port, child);
	} finally {
		if (child.exitCode === null) child.kill("SIGKILL");
		await withTimeout(
			Promise.all([child.exited, stderr]),
			5000,
			"listener child exit",
		);
	}
}

describe("unreferenced native server lifetime", () => {
	it("keeps serving after the last reference is dropped and GC runs", async () => {
		await withListener(
			`
const port = ${LISTEN}.address.port;
for (let round = 0; round < 5; round++) {
	Bun.gc(true);
	await Bun.sleep(20);
}
console.log("PORT " + port);
`,
			async (port) => {
				expect(await dial(port)).toBe("connected");
			},
		);
	}, 30_000);

	it("a process whose only reference is a module-level const keeps serving", async () => {
		await withListener(
			`const server = ${LISTEN}; console.log("PORT " + server.address.port);`,
			async (port, child) => {
				await Bun.sleep(3000);
				expect(child.exitCode).toBeNull();
				expect(await dial(port)).toBe("connected");
				expect(child.exitCode).toBeNull();
			},
		);
	}, 30_000);

	it("holds a handle from a successful start until close and never for a failed start", async () => {
		const before = liveServerCountForTests();
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			expect(liveServerCountForTests()).toBe(before + 1);
			expect(() =>
				createServer({
					port: server.address.port,
					host: "127.0.0.1",
					tls: { certPem: "", keyPem: "" },
					onSession: () => {},
				}),
			).toThrow(
				expect.objectContaining({
					code: E_INTERNAL,
					message: expect.stringMatching(/^E_INTERNAL: server startup failed/),
				}),
			);
			expect(liveServerCountForTests()).toBe(before + 1);
		} finally {
			await withTimeout(server.close(), 5000, "retained server close");
		}
		expect(liveServerCountForTests()).toBe(before);
	}, 10_000);

	it("a closed server lets the process exit on its own", async () => {
		const { exitCode, stdout, stderr } = await runChild(
			`
const { createServer } = await import(PUBLIC_MODULE);
const server = ${LISTEN};
await server.close();
console.log("CLOSED");
`,
			{},
			10_000,
		);
		expect(exitCode, stderr).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("CLOSED");
	}, 30_000);

	// The handle outlives its close here, so only the close itself can let
	// the event callbacks go: nothing finalizes the handle before exit.
	it("a closed server lets the process exit while its handle is still held", async () => {
		const { exitCode, stdout, stderr } = await runChild(
			`
const { createServer } = await import(PUBLIC_MODULE);
const server = ${LISTEN};
await server.close();
(globalThis as { heldServer?: unknown }).heldServer = server;
console.log("CLOSED");
`,
			{},
			10_000,
		);
		expect(exitCode, stderr).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("CLOSED");
	}, 30_000);
});
