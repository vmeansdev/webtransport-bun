/**
 * Runs promise-teardown-child.ts for one side under Bun, Node or Deno and returns
 * how the process ended: its exit code, its stderr, and the `__RESULT__`
 * line it printed (whether it outlived the worker, which native methods
 * had a promise pending when the worker was terminated and, for a side that
 * reports it, how many of each).
 */
import { fileURLToPath } from "node:url";

const HELPERS = new URL("./", import.meta.url);
const CHILD = fileURLToPath(new URL("promise-teardown-child.ts", HELPERS));
const NODE_TS = new URL("node-ts-register.mjs", HELPERS).href;
const PACKAGE = fileURLToPath(new URL("../..", import.meta.url));

export const teardownRuntimes =
	process.env.WEBTRANSPORT_TEARDOWN_DENO === "1"
		? (["node", "bun", "deno"] as const)
		: (["node", "bun"] as const);

const RUNTIMES = {
	deno: () => {
		const deno = Bun.which("deno");
		if (!deno) throw new Error("deno is not on PATH");
		return [deno, "run", "-A", "--unstable-sloppy-imports", CHILD];
	},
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

export type TeardownSide =
	| "server"
	| "client"
	| "client-streams"
	| "read-group"
	| "tls"
	| "streams";

export async function runTeardownChild(
	runtime: keyof typeof RUNTIMES,
	side: TeardownSide,
): Promise<{
	exitCode: number;
	stderr: string;
	result:
		| {
				survived?: boolean;
				pending?: string[];
				depth?: Record<string, number>;
		  }
		| undefined;
}> {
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
	// Both callers assert the actual exit and Rust panic together before
	// checking survival. Keep a clean exit with a worker panic observable.
	if (exitCode !== 0 || stderr.includes("panicked")) {
		console.error(
			`${runtime} ${side} exited ${exitCode}, signal ${proc.signalCode ?? "none"}\nstdout: ${stdout}\nstderr: ${stderr}`,
		);
		return { exitCode, stderr, result: undefined };
	}
	if (
		proc.signalCode ||
		/panicked|fatal error|check failed|aborted/i.test(`${stdout}\n${stderr}`)
	)
		throw new Error(
			`${runtime} ${side} exited ${exitCode}, signal ${proc.signalCode ?? "none"}\nstdout: ${stdout}\nstderr: ${stderr}`,
		);
	const line = stdout
		.split("\n")
		.find((l) => l.startsWith("__RESULT__"))
		?.slice("__RESULT__".length);
	const result = line ? JSON.parse(line) : undefined;
	if (
		process.env.WEBTRANSPORT_TEARDOWN_DENO === "1" &&
		result?.survived === true
	)
		console.log(`TEARDOWN_RESULT ${runtime} ${side}`);
	return { exitCode, stderr, result };
}
