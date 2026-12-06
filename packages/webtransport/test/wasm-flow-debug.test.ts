import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
} from "../src/backend.js";
import { InMemoryRelay } from "../src/wasm-relay.js";
import { loadWasmModule, wasmAvailable } from "./helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const WT_MAX_SESSIONS = "0xc671706a";
const WT_INITIAL_MAX_STREAMS_BIDI = 0x2b65n;
const WT_MAX_STREAMS_BIDI = 0x190b4d3fn;

async function until(check: () => boolean, label: string): Promise<void> {
	const deadline = Date.now() + 3000;
	while (!check()) {
		if (Date.now() > deadline) throw new Error(`timed out: ${label}`);
		await Bun.sleep(5);
	}
}

// Phase-0 instrumentation for the flow-control work: the interop harness uses
// these to measure what browsers send and accept. Removed with the instrumentation.
describe("wasm flow-control instrumentation", () => {
	test.skipIf(!wasmAvailable)(
		"reports the peer's SETTINGS, appends ours, and carries a capsule to the peer",
		async () => {
			const relay = new InMemoryRelay();
			const serverSessions: WasmSession[] = [];
			const server = createWasmServer(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 4433 }),
				(session) => serverSessions.push(session),
				"127.0.0.1:4433",
				"127.0.0.1:5544",
			);
			server.endpoint.debugSetExtraSettings([
				[WT_INITIAL_MAX_STREAMS_BIDI, 7n],
			]);

			const { session, manager: client } = await connectWasm(
				wasm,
				relay.endpoint({ address: "127.0.0.1", port: 5544 }),
				"localhost",
				"127.0.0.1:5544",
				"127.0.0.1:4433",
			);
			try {
				await session.ready;
				await until(() => serverSessions.length === 1, "server session");
				const serverSession = serverSessions[0] as WasmSession;

				// Each side sees the other's SETTINGS, the appended pair included.
				const fromServer = client.endpoint.peerSettings(session.conn);
				expect(fromServer).toContainEqual([WT_MAX_SESSIONS, "2"]);
				expect(fromServer).toContainEqual(["0x2b65", "7"]);
				expect(server.endpoint.peerSettings(serverSession.conn)).toContainEqual(
					[WT_MAX_SESSIONS, "2"],
				);
				expect(client.endpoint.peerSettings(0xffff)).toBeNull();

				// A capsule the engine does not understand is skipped, and recorded.
				expect(
					server.endpoint.debugSendSessionCapsule(
						serverSession.conn,
						serverSession.sessionId,
						WT_MAX_STREAMS_BIDI,
						42n,
					),
				).toBe(true);
				expect(
					server.endpoint.debugSendSessionCapsule(0xffff, 0n, 1n, 1n),
				).toBe(false);
				let seen: [string, string, string][] = [];
				await until(() => {
					seen = seen.concat(
						client.endpoint.debugTakeSkippedCapsules(session.conn),
					);
					return seen.length > 0;
				}, "capsule reaches the client");
				expect(seen).toEqual([
					[session.sessionId.toString(), "0x190b4d3f", "42"],
				]);
				expect(client.endpoint.debugTakeSkippedCapsules(session.conn)).toEqual(
					[],
				);
			} finally {
				session.close();
				client.close();
				server.close();
			}
		},
	);
});
