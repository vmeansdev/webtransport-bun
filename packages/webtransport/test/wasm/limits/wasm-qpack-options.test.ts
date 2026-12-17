import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	normalizeWasmEndpointOptions,
	type WasmSession,
} from "../../../src/wasm/api.js";
import type { WasmModule } from "../../../src/wasm/endpoint/endpoint.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

describe("wasm dynamic QPACK options", () => {
	test("defaults omit QPACK fields (Chromium-safe capacity 0)", () => {
		const n = normalizeWasmEndpointOptions({});
		expect(n, "omit QPACK default qpackMaxTableCapacity").not.toHaveProperty(
			"qpackMaxTableCapacity",
		);
		expect(n, "omit QPACK default qpackBlockedStreams").not.toHaveProperty(
			"qpackBlockedStreams",
		);
		expect(n, "omit QPACK default enableDynamicQpack").not.toHaveProperty(
			"enableDynamicQpack",
		);
	});

	test("enableDynamicQpack aliases 4096/16", () => {
		const n = normalizeWasmEndpointOptions({ enableDynamicQpack: true });
		expect(n.enableDynamicQpack).toBe(true);
		expect(n.qpackMaxTableCapacity).toBe(4096);
		expect(n.qpackBlockedStreams).toBe(16);
	});

	// The two options together were the untested combination, and wasm used to
	// answer it differently from native: the boolean won and the number was
	// dropped. Identical options must resolve to the same advertised capacity on
	// both backends.
	test("explicit capacity wins over enableDynamicQpack", () => {
		const n = normalizeWasmEndpointOptions({
			enableDynamicQpack: true,
			qpackMaxTableCapacity: 8192,
		});
		expect(n.qpackMaxTableCapacity).toBe(8192);
		expect(n.qpackBlockedStreams).toBe(16);
	});

	test("an explicit capacity of 0 beats enableDynamicQpack", () => {
		const n = normalizeWasmEndpointOptions({
			enableDynamicQpack: true,
			qpackMaxTableCapacity: 0,
		});
		expect(n.qpackMaxTableCapacity).toBe(0);
		expect(n, "zero capacity omits blocked streams").not.toHaveProperty(
			"qpackBlockedStreams",
		);
	});

	test("explicit capacity>0 defaults blocked streams to 16", () => {
		const n = normalizeWasmEndpointOptions({ qpackMaxTableCapacity: 2048 });
		expect(n.qpackMaxTableCapacity).toBe(2048);
		expect(n.qpackBlockedStreams).toBe(16);
	});

	test.skipIf(!wasmAvailable)(
		"wasm↔wasm session establishes with enableDynamicQpack",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "127.0.0.1", port: 4433 };
			const clientAddr = { address: "127.0.0.1", port: 5544 };
			const serverSessions: WasmSession[] = [];
			const qpackOpts = { enableDynamicQpack: true as const };

			const configs: unknown[] = [];
			const observed: WasmModule = {
				...wasm,
				wt_new_endpoint_with_options(json) {
					configs.push(JSON.parse(json));
					return wasm.wt_new_endpoint_with_options(json);
				},
			};
			const server = createWasmServer(
				observed,
				relay.endpoint(serverAddr),
				(session) => {
					serverSessions.push(session);
				},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				qpackOpts,
			);

			// connectWasm awaits session.ready before resolving.
			const { session: primary, manager: clientMgr } = await connectWasm(
				observed,
				relay.endpoint(clientAddr),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
				qpackOpts,
			);
			try {
				expect(serverSessions.length).toBe(1);
				expect(configs).toHaveLength(2);
				const enabled = {
					enableDynamicQpack: true,
					qpackMaxTableCapacity: 4096,
					qpackBlockedStreams: 16,
				};
				expect(configs[0], "server QPACK constructor settings").toMatchObject({
					isServer: true,
					...enabled,
				});
				expect(configs[1], "client QPACK constructor settings").toMatchObject({
					isServer: false,
					...enabled,
				});
			} finally {
				primary.close();
				await Promise.all([clientMgr.close(), server.close()]);
			}
		},
	);
});
