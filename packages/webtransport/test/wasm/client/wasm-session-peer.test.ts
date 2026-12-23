import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
} from "../../../src/wasm/api.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import { withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

describe("wasm session peer", () => {
	test.skipIf(!wasmAvailable)(
		"each side reports the other's address, matching native ServerSession.peer",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "192.0.2.41", port: 4471 };
			const clientAddr = { address: "198.51.100.55", port: 5571 };

			const accepted = Promise.withResolvers<WasmSession>();
			const server = createWasmServer(
				wasm,
				relay.endpoint(serverAddr),
				(session: WasmSession) => {
					accepted.resolve(session);
				},
				`${serverAddr.address}:${serverAddr.port}`,
				`${clientAddr.address}:${clientAddr.port}`,
			);

			const { session, manager } = await connectWasm(
				wasm,
				relay.endpoint(clientAddr),
				"localhost",
				`${clientAddr.address}:${clientAddr.port}`,
				`${serverAddr.address}:${serverAddr.port}`,
			);
			try {
				await withTimeout(session.ready, 3000, "session ready");

				const remote = await withTimeout(
					accepted.promise,
					5000,
					"wasm server accepted a session",
				);
				// The client's view is the server's bind address, and vice versa.
				expect(session.peer, "client sees remote server").toEqual({
					ip: serverAddr.address,
					port: serverAddr.port,
				});
				expect(remote.peer, "server sees remote client").toEqual({
					ip: clientAddr.address,
					port: clientAddr.port,
				});
			} finally {
				await Promise.all([manager.close(), server.close()]);
			}
		},
	);

	test.skipIf(!wasmAvailable)(
		"peer falls back to 0.0.0.0:0 once the connection is gone",
		async () => {
			const relay = new InMemoryRelay();
			const serverAddr = { address: "192.0.2.41", port: 4472 };
			const clientAddr = { address: "198.51.100.55", port: 5572 };

			const server = createWasmServer(
				wasm,
				relay.endpoint(serverAddr),
				() => {},
				`${serverAddr.address}:${serverAddr.port}`,
				`${clientAddr.address}:${clientAddr.port}`,
			);

			const { session, manager } = await connectWasm(
				wasm,
				relay.endpoint(clientAddr),
				"localhost",
				`${clientAddr.address}:${clientAddr.port}`,
				`${serverAddr.address}:${serverAddr.port}`,
			);
			try {
				await withTimeout(session.ready, 3000, "session ready");
				expect(session.peer).toEqual({
					ip: serverAddr.address,
					port: serverAddr.port,
				});

				const closing = manager.close();
				expect(session.peer).toEqual({ ip: "0.0.0.0", port: 0 });

				await withTimeout(closing, 3000, "manager closes");
				expect(session.peer, "after manager shutdown").toEqual({
					ip: "0.0.0.0",
					port: 0,
				});
			} finally {
				await Promise.all([manager.close(), server.close()]);
			}
		},
	);
});
