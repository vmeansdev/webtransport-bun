/**
 * Native UDP socket send-buffer knob for server startup. Default 0 keeps the
 * upstream bind path untouched; a nonzero request is resolved once per process
 * and must either start with that requested knob attested or fail closed with
 * explicit OS-limit diagnostics.
 */

import { describe, expect, it } from "bun:test";
import { runChild } from "../../helpers/child.js";

const REQUESTED = "26214400";

const CHILD = `
const { __TESTING__, createServer } = await import(${JSON.stringify(
	new URL("../../../src/index.ts", import.meta.url).href,
)});
const server = createServer({
	port: 0,
	tls: { certPem: "", keyPem: "" },
	onSession: () => {},
});
console.log("serverUdpSendBufferBytes=" + __TESTING__.serverInternals(server).serverUdpSendBufferBytes());
await server.close();
`;

async function child(value: string | undefined) {
	const {
		exitCode: code,
		stdout,
		stderr,
	} = await runChild(
		CHILD,
		{ WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES: value },
		50000,
	);
	return { code, stdout, stderr };
}

describe("server udp send buffer", () => {
	it("defaults to 0 in a process that set no override", async () => {
		const { code, stdout } = await child(undefined);
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("serverUdpSendBufferBytes=0");
	}, 60000);

	it("treats an explicit zero as the untouched default path", async () => {
		const { code, stdout, stderr } = await child("0");
		expect(code).toBe(0);
		expect(stderr).not.toContain("WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES");
		expect(stdout.split(/\r?\n/)).toContain("serverUdpSendBufferBytes=0");
	}, 60_000);

	it("warns once and falls back to the default path on a malformed override", async () => {
		const { code, stdout, stderr } = await child("65535");
		expect(code).toBe(0);
		expect(stdout.split(/\r?\n/)).toContain("serverUdpSendBufferBytes=0");
		expect(stderr).toContain(
			"webtransport-native: warning: WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES must be unset, empty, 0, or an integer 65536..=67108864, got '65535'; ignoring it and using the default (0, the default bind path)",
		);
		expect(
			stderr.split("WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES").length - 1,
		).toBe(1);
		expect(stderr).not.toContain("server startup failed");
	}, 60_000);

	it("either starts with the requested knob or fails explicitly on an OS send-buffer cap", async () => {
		const { code, stdout, stderr } = await child(REQUESTED);
		if (code === 0) {
			expect(stderr).not.toContain(
				"WEBTRANSPORT_NATIVE_SERVER_UDP_SNDBUF_BYTES",
			);
			expect(stdout.split(/\r?\n/)).toContain(
				`serverUdpSendBufferBytes=${REQUESTED}`,
			);
			return;
		}
		expect(stderr).toContain("E_INTERNAL: server startup failed:");
		expect(code).toBe(1);
		const failure =
			/effective UDP send buffer size (\d+) is below requested (\d+)\b/.exec(
				stderr,
			);
		expect(failure?.[2]).toBe(REQUESTED);
		expect(Number(failure?.[1])).toBeLessThan(Number(REQUESTED));
	}, 60_000);
});
