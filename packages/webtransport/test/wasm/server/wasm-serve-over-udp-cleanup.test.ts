import { describe, expect, spyOn, test } from "bun:test";
import { serveOverUdp, WasmTransportManager } from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import type { UdpTransport } from "../../../src/wasm/transport/wasm-relay.js";

import { fakeModuleWithHostTokens } from "../../helpers/wasm-limits-setup.js";

// serveOverUdp creates a wasm-side endpoint, then adopts it into a manager.
// Between those two steps the endpoint is owned by nobody, so a failure there
// must free it explicitly or the eid leaks for the process lifetime.
describe("serveOverUdp endpoint cleanup", () => {
	function fakeWasm(closed: number[]): WasmModule {
		return {
			wt_new_server_with_options: () =>
				JSON.stringify({ eid: 77, hashBase64: "aGFzaA==" }),
			wt_close_endpoint: (eid: number) => {
				closed.push(eid);
			},
		} as unknown as WasmModule;
	}

	function transportFailingToWire(): UdpTransport {
		return {
			localPort: 4433,
			send() {},
			onPacket() {
				// WasmEndpoint wires its receive callback here, so this is the
				// first thing to run after the endpoint exists wasm-side.
				throw new Error("transport wiring failed");
			},
			close() {
				closedTransport = true;
			},
		};
	}
	let closedTransport = false;

	test("frees the wasm endpoint when adoption fails", async () => {
		closedTransport = false;
		const closed: number[] = [];
		await expect(
			serveOverUdp(fakeWasm(closed), async () => transportFailingToWire(), {
				localAddress: "127.0.0.1",
				localPort: 4433,
				onSession: () => {},
			}),
		).rejects.toThrow("transport wiring failed");

		// The endpoint that wt_new_server_with_options handed back must be freed.
		expect(closed).toEqual([77]);
		expect(closedTransport).toBe(true);
	});

	for (const adopted of [false, true]) {
		test(`a server startup failure ${adopted ? "after" : "before"} adoption awaits UDP disposal and preserves the original error`, async () => {
			const freed: number[] = [];
			const wasm = fakeModuleWithHostTokens(new Set());
			wasm.wt_new_server_with_options = () =>
				adopted
					? JSON.stringify({ eid: 77, hashBase64: "aGFzaA==" })
					: "invalid JSON";
			wasm.wt_close_endpoint = (eid) => {
				freed.push(eid);
			};
			let udpCloses = 0;
			const udp: UdpTransport = {
				send() {},
				onPacket() {},
				async close() {
					await Bun.sleep(0);
					udpCloses++;
					throw new Error("UDP cleanup failed");
				},
			};
			const configure = spyOn(WasmTransportManager.prototype, "setLog");
			if (adopted)
				configure.mockImplementationOnce(() => {
					throw new Error("manager configuration failed");
				});
			try {
				await expect(
					serveOverUdp(wasm, async () => udp, {
						localPort: 4433,
						onSession() {},
						log() {},
					}),
				).rejects.toThrow(
					adopted
						? "manager configuration failed"
						: "wt_new_server returned invalid JSON",
				);
				expect(udpCloses).toBe(1);
				expect(freed).toEqual(adopted ? [77] : []);
			} finally {
				configure.mockRestore();
			}
		});
	}

	test("does not free the endpoint when startup succeeds", async () => {
		const closed: number[] = [];
		let udpCloses = 0;
		const transport: UdpTransport = {
			localPort: 4433,
			send() {},
			onPacket() {},
			close() {
				udpCloses++;
			},
		};
		const started = await serveOverUdp(
			fakeWasm(closed),
			async () => transport,
			{
				localAddress: "127.0.0.1",
				localPort: 4433,
				onSession: () => {},
			},
		);
		// Ownership transferred to the manager; serveOverUdp must not free it.
		try {
			expect(closed).toEqual([]);
			expect(udpCloses).toBe(0);
			expect(started.localPort).toBe(4433);
		} finally {
			await started.manager.close();
		}
		expect(closed).toEqual([77]);
		expect(udpCloses).toBe(1);
	});
});
