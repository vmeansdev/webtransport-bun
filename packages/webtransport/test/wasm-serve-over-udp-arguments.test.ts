import { describe, expect, test } from "bun:test";
import { serveOverUdp } from "../src/backend.js";
import type { WasmModule } from "../src/backend-wasm.js";
import type { UdpTransport } from "../src/wasm-relay.js";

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
});
