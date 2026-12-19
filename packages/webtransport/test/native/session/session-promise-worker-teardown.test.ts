/**
 * A worker terminated while its native session has promise operations in
 * flight must leave the process running. The server session's operations
 * (datagram reads, sends and discards, stream accepts and capacity waits,
 * the drain wait) and the client session's datagram and drain operations
 * settle through a threadsafe function the host finalizes at teardown, so a
 * settle after the worker is gone does nothing. They settled through
 * napi-rs's `spawn_future`, whose function has no finalizer: Node aborted
 * the process (uv_mutex_lock in napi_call_threadsafe_function). Bun did not,
 * so the Node run is the one that tells the two apart. Each run is a child
 * process, so an abort fails this test rather than the run.
 */
import { describe, expect, it } from "bun:test";
import { fileURLToPath } from "node:url";

const HELPERS = new URL("../../helpers/", import.meta.url);
const CHILD = fileURLToPath(new URL("promise-teardown-child.ts", HELPERS));
const NODE_TS = fileURLToPath(new URL("node-ts-register.mjs", HELPERS));
const PACKAGE = fileURLToPath(new URL("../../..", import.meta.url));

const RUNTIMES = {
	bun: () => [process.execPath, CHILD],
	node: () => {
		const node = Bun.which("node");
		if (!node) throw new Error("node is not on PATH");
		return [
			node,
			"--experimental-transform-types",
			"--no-warnings",
			"--import",
			NODE_TS,
			CHILD,
		];
	},
};

const PENDING = {
	server: [
		"acceptUniStream",
		"discardDatagram",
		"readDatagramBatch",
		"sendDatagramBatch",
		"waitBidiCapacity",
		"waitDraining",
	],
	client: ["readDatagramBatch", "sendDatagramBatch", "waitDraining"],
};

async function run(runtime: keyof typeof RUNTIMES, side: "server" | "client") {
	const proc = Bun.spawn([...RUNTIMES[runtime](), side], {
		cwd: PACKAGE,
		env: {
			...process.env,
			WEBTRANSPORT_SUPPRESS_INSECURE_SKIP_VERIFY_WARN: "1",
		},
		stdout: "pipe",
		stderr: "pipe",
	});
	let timer: ReturnType<typeof setTimeout> | undefined;
	const deadline = new Promise<"timeout">((resolve) => {
		timer = setTimeout(() => resolve("timeout"), 40_000);
	});
	const finished = Promise.all([
		proc.exited,
		new Response(proc.stdout).text(),
		new Response(proc.stderr).text(),
	]);
	const outcome = await Promise.race([finished, deadline]);
	clearTimeout(timer);
	if (outcome === "timeout") {
		proc.kill("SIGKILL");
		await proc.exited;
		throw new Error(`${runtime} ${side} child did not exit within 40 s`);
	}
	const [exitCode, stdout, stderr] = outcome;
	const line = stdout
		.split("\n")
		.find((l) => l.startsWith("__RESULT__"))
		?.slice("__RESULT__".length);
	return { exitCode, stderr, result: line ? JSON.parse(line) : undefined };
}

describe("a worker terminated with session promises in flight", () => {
	for (const runtime of ["node", "bun"] as const) {
		for (const side of ["server", "client"] as const) {
			it(`leaves the ${runtime} process running (${side} session)`, async () => {
				const { exitCode, stderr, result } = await run(runtime, side);
				expect({ exitCode, stderr: stderr.includes("panicked") }).toEqual({
					exitCode: 0,
					stderr: false,
				});
				expect(result?.survived).toBe(true);
				// The operations were in flight when the worker went.
				expect([...(result?.pending ?? [])].sort()).toEqual(
					expect.arrayContaining(PENDING[side]),
				);
			}, 45_000);
		}
	}
});
