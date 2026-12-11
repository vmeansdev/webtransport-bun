/**
 * A listening server must stay up until close(), even when the app keeps no
 * reference to the returned object: the Getting Started sample is a
 * module-level `const server = createServer(...)` that nothing else touches.
 * Once closed, the server must not keep the process alive.
 */

import { describe, expect, it } from "bun:test";
import { fileURLToPath } from "node:url";
import { connect, createServer } from "../../../src/index.js";
import { liveServerCountForTests } from "../../../src/native/server/server.js";
import { readWithTimeout, withTimeout } from "../../helpers/harness.js";

const INDEX_URL = new URL("../../../src/index.ts", import.meta.url).href;
const REPO_ROOT = fileURLToPath(new URL("../../../../..", import.meta.url));

function childScript(afterListen: string): string {
	return `
const { createServer } = await import(${JSON.stringify(INDEX_URL)});
const server = createServer({
	port: 0,
	host: "127.0.0.1",
	tls: { certPem: "", keyPem: "" },
	onSession: () => {},
});
console.log("PORT " + server.address.port);
${afterListen}
`;
}

function spawnChild(afterListen: string) {
	return Bun.spawn(["bun", "-e", childScript(afterListen)], {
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
			const match = /PORT (\d+)/.exec(text);
			if (match) return Number(match[1]);
			const chunk = await readWithTimeout(reader, 15_000, "child port line");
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

function listenWithoutKeepingTheHandle(): number {
	return createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
	}).address.port;
}

describe("unreferenced native server lifetime", () => {
	it("keeps serving after the last reference is dropped and GC runs", async () => {
		const port = listenWithoutKeepingTheHandle();
		for (let round = 0; round < 5; round++) {
			Bun.gc(true);
			await Bun.sleep(20);
		}
		expect(await dial(port)).toBe("connected");
	}, 20_000);

	it("a process whose only reference is a module-level const keeps serving", async () => {
		const child = spawnChild("");
		try {
			const port = await readPort(child.stdout);
			await Bun.sleep(3000);
			expect(child.exitCode).toBeNull();
			expect(await dial(port)).toBe("connected");
			expect(child.exitCode).toBeNull();
		} finally {
			child.kill();
			await withTimeout(child.exited, 5000, "child exit after kill");
		}
	}, 30_000);

	it("holds a handle from a successful start until close and never for a failed start", async () => {
		const before = liveServerCountForTests();
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		expect(liveServerCountForTests()).toBe(before + 1);
		expect(() =>
			createServer({
				port: server.address.port,
				host: "127.0.0.1",
				tls: { certPem: "", keyPem: "" },
				onSession: () => {},
			}),
		).toThrow();
		expect(liveServerCountForTests()).toBe(before + 1);
		await server.close();
		expect(liveServerCountForTests()).toBe(before);
	});

	it("a closed server lets the process exit on its own", async () => {
		const child = spawnChild('await server.close();\nconsole.log("CLOSED");');
		try {
			const code = await withTimeout(child.exited, 10_000, "exit after close");
			const stdout = await new Response(child.stdout).text();
			expect(code).toBe(0);
			expect(stdout).toContain("CLOSED");
		} finally {
			child.kill();
		}
	}, 30_000);
});
