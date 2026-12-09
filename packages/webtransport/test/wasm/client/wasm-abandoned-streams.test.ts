import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
} from "../../../src/wasm/api.js";
import { InMemoryRelay } from "../../../src/wasm/transport/wasm-relay.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

async function until(check: () => boolean, ms = 3000): Promise<void> {
	const deadline = Date.now() + ms;
	while (!check() && Date.now() < deadline) await Bun.sleep(5);
}

describe("wasm streams the application drops", () => {
	// docs/OPERATIONS.md, "Abandoned streams": the session holds every stream
	// object, so a dropped one keeps its slot until the session closes, as
	// native W3C server streams do, and garbage collection releases nothing.
	test.skipIf(!wasmAvailable)(
		"hold their slots through garbage collection until the session closes",
		async () => {
			const relay = new InMemoryRelay();
			const sessions: WasmSession[] = [];
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				(session) => {
					sessions.push(session);
					session.onIncomingStream(() => {});
				},
				"127.0.0.1:4433",
				"127.0.0.1:5544",
				{ wtMaxSessions: 1 },
			);
			const { session: client, manager } = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 5544 }),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);
			try {
				await client.ready;
				for (let i = 0; i < 2; i++) {
					client.createBidirectionalStream().write(Uint8Array.of(1));
					client.createUnidirectionalStream().write(Uint8Array.of(1));
				}
				await until(() => sessions[0]?.metricsSnapshot().streamsActive === 4);
				const accepted = sessions[0] as WasmSession;
				expect(accepted.metricsSnapshot().streamsActive).toBe(4);

				for (let i = 0; i < 5; i++) {
					Bun.gc(true);
					await Bun.sleep(20);
				}
				expect(accepted.metricsSnapshot().streamsActive).toBe(4);
				expect(client.metricsSnapshot().streamsActive).toBe(4);
				expect("streamsAbandoned" in accepted.metricsSnapshot()).toBe(false);

				accepted.close();
				await until(
					() =>
						accepted.metricsSnapshot().streamsActive === 0 &&
						client.metricsSnapshot().streamsActive === 0,
				);
				expect(accepted.metricsSnapshot().streamsActive).toBe(0);
				expect(client.metricsSnapshot().streamsActive).toBe(0);
			} finally {
				manager.close();
				server.close();
			}
		},
	);
});
