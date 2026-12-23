/**
 * The server runtime's Tokio worker count: 2 unless the supported
 * `WEBTRANSPORT_NATIVE_SERVER_WORKERS` names another from 1 to 1024.
 *
 * The runtime is a process-global `Lazy`, so the override can only be proven
 * from a fresh process: the in-process case pins the default, and the override
 * and refusal cases each spawn their own child.
 */

import { describe, expect, it } from "bun:test";
import { runChild } from "../../helpers/child.js";

const CHILD = `
const { __TESTING__, createServer } = await import(${JSON.stringify(
	new URL("../../../src/index.ts", import.meta.url).href,
)});
const server = createServer({
	port: 0,
	tls: { certPem: "", keyPem: "" },
	onSession: () => {},
});
console.log("workers=" + __TESTING__.serverInternals(server).serverWorkerThreads());
await server.close();
`;

async function childWorkers(value: string | undefined) {
	const {
		exitCode: code,
		stdout,
		stderr,
	} = await runChild(
		CHILD,
		{ WEBTRANSPORT_NATIVE_SERVER_WORKERS: value },
		50000,
	);
	return { code, stdout, stderr };
}

describe("server worker threads", () => {
	for (const count of ["1", "3", "12"]) {
		it(`reports ${count} when the override asked for ${count}`, async () => {
			const { code, stdout, stderr } = await childWorkers(count);
			expect({ code, stderr }).toEqual({ code: 0, stderr: "" });
			expect(stdout.split(/\r?\n/)).toContain(`workers=${count}`);
		}, 60_000);
	}

	it("reports the default when the override is unset", async () => {
		const { code, stdout } = await childWorkers(undefined);
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("workers=2");
	}, 60_000);

	// A wrong setting must never take the process down: it warns once and falls
	// back to the default, not a clamp.
	it("warns once and falls back to 2 on an out-of-range override", async () => {
		const { code, stdout, stderr } = await childWorkers("1025");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("workers=2");
		expect(stderr).toContain("WEBTRANSPORT_NATIVE_SERVER_WORKERS");
		expect(stderr).toContain("'1025'");
		expect(stderr).toContain("default (2)");
		expect(stderr.split("WEBTRANSPORT_NATIVE_SERVER_WORKERS").length - 1).toBe(
			1,
		);
	}, 60_000);

	it("warns and falls back to 2 on a non-numeric override", async () => {
		const { code, stdout, stderr } = await childWorkers("abc");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("workers=2");
		expect(stderr).toContain("WEBTRANSPORT_NATIVE_SERVER_WORKERS");
		expect(stderr).toContain("'abc'");
		expect(stderr).toContain("default (2)");
		expect(stderr.split("WEBTRANSPORT_NATIVE_SERVER_WORKERS").length - 1).toBe(
			1,
		);
	}, 60_000);
});
