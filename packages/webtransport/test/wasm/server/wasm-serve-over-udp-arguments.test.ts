import { describe, expect, test } from "bun:test";
import { serveOverUdp } from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import type { UdpTransport } from "../../../src/wasm/transport/wasm-relay.js";

// serveOverUdp refuses what createServer refuses, before it binds anything.
const wasm = {
	wt_new_server_with_options: () =>
		JSON.stringify({ eid: 1, hashBase64: "aGFzaA==" }),
	wt_close_endpoint: () => {},
} as unknown as WasmModule;

async function refusal(opts: Record<string, unknown>) {
	let bound = false;
	const bind = async (): Promise<UdpTransport> => {
		bound = true;
		return { localPort: 4433, send() {}, onPacket() {}, close() {} };
	};
	try {
		const started = await serveOverUdp(wasm, bind, {
			localAddress: "127.0.0.1",
			localPort: 4433,
			onSession: () => {},
			...opts,
		} as never);
		started.manager.close();
		return { accepted: true, bound };
	} catch (error) {
		const e = error as { code?: string; message: string; name: string };
		return { code: e.code, name: e.name, message: e.message, bound };
	}
}

describe("serveOverUdp option refusals", () => {
	test("a certPem or keyPem without the other is E_INVALID_ARGUMENT", async () => {
		for (const half of [{ certPem: "PEM" }, { keyPem: "PEM" }]) {
			expect(await refusal(half)).toEqual({
				code: "E_INVALID_ARGUMENT",
				name: "WebTransportError",
				message:
					"E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted",
				bound: false,
			});
		}
	});

	test("localPort and localAddress follow createServer's port and host rule", async () => {
		const invalid = (message: string) => ({
			code: "E_INVALID_ARGUMENT",
			name: "WebTransportError",
			message: `E_INVALID_ARGUMENT: ${message}`,
			bound: false,
		});
		const port = (got: string) =>
			invalid(
				`localPort must be an integer in 0..65535 (0 selects an ephemeral port), got ${got}`,
			);
		expect(await refusal({ localPort: "0" })).toEqual(port("0"));
		expect(await refusal({ localPort: -1 })).toEqual(port("-1"));
		expect(await refusal({ localPort: 65536 })).toEqual(port("65536"));
		expect(await refusal({ localPort: 1.5 })).toEqual(port("1.5"));
		expect(await refusal({ localPort: undefined })).toEqual(port("undefined"));
		expect(await refusal({ localAddress: "localhost" })).toEqual(
			invalid(
				'localAddress must be an IPv4 or IPv6 address, got "localhost"; use "127.0.0.1" or "::1" for loopback, "0.0.0.0" for all IPv4 interfaces, or "::" for all interfaces (IPv4 and IPv6)',
			),
		);
		expect(await refusal({ localAddress: 7 })).toEqual(
			invalid("localAddress must be a string IP address"),
		);
		expect(await refusal({ localAddress: "[::1]" })).toEqual({
			accepted: true,
			bound: true,
		});
	});
});
