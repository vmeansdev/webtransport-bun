/**
 * A close's reason comes from that close's own event, never from the
 * endpoint-global last-error slot. Real engine: `createWasmServer` +
 * `connectWasm` over loopback `BunUdpTransport`; every wait is bounded.
 */

import { describe, expect, test } from "bun:test";
import {
	connectWasm,
	createWasmServer,
	type WasmSession,
	type WasmTransportManager,
} from "../../../src/wasm/api.js";
import { BunUdpTransport } from "../../../src/wasm/transport/bun-udp.js";
import { waitFor, withTimeout } from "../../helpers/harness.js";
import {
	loadWasmModule,
	wasmAvailable,
} from "../../helpers/wasm-availability.js";

const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

const WAIT_MS = 10_000;
const BIG = 2 * 1024 * 1024;

const OPEN_RATE_LIMITS = {
	handshakesPerSec: 1000,
	handshakesBurst: 1000,
	streamOpensPerSec: 100_000,
	streamOpensBurst: 100_000,
	datagramsIngressPerSec: 1_000_000,
	datagramsIngressBurst: 1_000_000,
};

type Client = { session: WasmSession; manager: WasmTransportManager };

async function startServer() {
	const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
	const port = serverUdp.localPort as number;
	const serverSessions: WasmSession[] = [];
	const serverManager = createWasmServer(
		wasm,
		serverUdp,
		(s) => {
			serverSessions.push(s);
		},
		`127.0.0.1:${port}`,
		"127.0.0.1:0",
		{ rateLimits: OPEN_RATE_LIMITS },
	);
	const clients: WasmTransportManager[] = [];
	const connect = async (): Promise<Client> => {
		const clientUdp = await BunUdpTransport.connect("127.0.0.1", port);
		const { session, manager } = await connectWasm(
			wasm,
			clientUdp,
			"localhost",
			"127.0.0.1:0",
			`127.0.0.1:${port}`,
		);
		clients.push(manager);
		await withTimeout(session.ready, WAIT_MS, "client session ready");
		return { session, manager };
	};
	return {
		serverManager,
		serverSessions,
		connect,
		cleanup: () => {
			for (const m of clients) m.close();
			serverManager.close();
		},
	};
}

/** Server writes 2 MiB to client A; returns how many engine writes were blocked. */
async function bigWriteOnA(
	h: Awaited<ReturnType<typeof startServer>>,
): Promise<{ client: Client; server: WasmSession; blocked: number }> {
	const client = await h.connect();
	await waitFor(
		() => h.serverSessions.length,
		(n) => n === 1,
		WAIT_MS,
		5,
		"server accepted A",
	);
	const server = h.serverSessions[0] as WasmSession;
	client.session.onIncomingStream((stream) => {
		stream.onData(() => {});
	});
	// Count engine writes that made no progress (the blocked ones). The module
	// object is frozen, so wrap it for this one endpoint only.
	const endpoint = (
		h.serverManager.endpoint as unknown as { ops: { wasm: typeof wasm } }
	).ops;
	const original = endpoint.wasm;
	let blocked = 0;
	endpoint.wasm = Object.create(original, {
		wt_stream_write: {
			value: (...args: Parameters<typeof original.wt_stream_write>) => {
				const n = original.wt_stream_write(...args);
				if (n === 0) blocked += 1;
				return n;
			},
		},
	});
	try {
		const stream = server.createUnidirectionalStream();
		await withTimeout(
			stream.writeAll(new Uint8Array(BIG).fill(7)),
			WAIT_MS * 3,
			"2 MiB writeAll on A",
		);
	} finally {
		endpoint.wasm = original;
	}
	return { client, server, blocked };
}

async function acceptB(h: Awaited<ReturnType<typeof startServer>>) {
	const b = await h.connect();
	await waitFor(
		() => h.serverSessions.length,
		(n) => n === 2,
		WAIT_MS,
		5,
		"server accepted B",
	);
	return { b, serverB: h.serverSessions[1] as WasmSession };
}

describe.skipIf(!wasmAvailable)("wasm close reason", () => {
	test("a clean connection close after a sibling's blocked writes carries only the peer's reason", async () => {
		const h = await startServer();
		try {
			const { blocked } = await bigWriteOnA(h);
			expect(blocked).toBeGreaterThan(0);
			const { b, serverB } = await acceptB(h);
			await b.manager.close();
			const info = await withTimeout(serverB.closed, WAIT_MS, "B closed");
			// The client's CONNECTION_CLOSE reason, as a native server reads it;
			// never the text of the sibling's blocked writes.
			expect(info.code).toBe(0);
			expect(info.reason).toBe("endpoint closed");
		} finally {
			h.cleanup();
		}
	}, 60_000);

	test("a clean session close after a sibling's blocked writes has an empty reason", async () => {
		const h = await startServer();
		try {
			expect((await bigWriteOnA(h)).blocked).toBeGreaterThan(0);
			const { b, serverB } = await acceptB(h);
			b.session.close();
			const info = await withTimeout(serverB.closed, WAIT_MS, "B closed");
			expect(info.code).toBe(0);
			expect(info.reason).toBe("");
		} finally {
			h.cleanup();
		}
	}, 60_000);

	test("an explicit close code and reason reach the peer unchanged", async () => {
		const h = await startServer();
		try {
			expect((await bigWriteOnA(h)).blocked).toBeGreaterThan(0);
			const { b, serverB } = await acceptB(h);
			b.session.close({ code: 42, reason: "bye" });
			const info = await withTimeout(serverB.closed, WAIT_MS, "B closed");
			expect(info.code).toBe(42);
			expect(info.reason).toBe("bye");
		} finally {
			h.cleanup();
		}
	}, 60_000);

	test("an engine-originated handshake timeout keeps its code despite stale endpoint text", async () => {
		// After the first session is up, the client's outbound packets are
		// blackholed, so a second connection on the same endpoint never gets an
		// answer and the engine times the handshake out itself.
		const serverUdp = await BunUdpTransport.bind("127.0.0.1", 0);
		const port = serverUdp.localPort as number;
		const serverManager = createWasmServer(
			wasm,
			serverUdp,
			() => {},
			`127.0.0.1:${port}`,
			"127.0.0.1:0",
			{ rateLimits: OPEN_RATE_LIMITS },
		);
		const clientUdp = await BunUdpTransport.connect("127.0.0.1", port);
		const { session, manager } = await connectWasm(
			wasm,
			clientUdp,
			"localhost",
			"127.0.0.1:0",
			`127.0.0.1:${port}`,
			{ limits: { handshakeTimeoutMs: 400 } },
		);
		try {
			await withTimeout(session.ready, WAIT_MS, "first session ready");
			clientUdp.send = () => {};
			// Leave stale text in the client endpoint's slot: an oversize
			// datagram sets it through the raw engine call.
			const raw = (manager.endpoint as unknown as { ops: { eid: number } }).ops;
			wasm.wt_send_datagram(
				raw.eid,
				session.conn,
				session.sessionId,
				new Uint8Array(100_000),
			);
			const second = manager.connectClient("localhost");
			const error = await withTimeout(
				second.ready.then(
					() => null,
					(e: unknown) => e,
				),
				WAIT_MS,
				"second ready settled",
			);
			expect((error as { code?: string } | null)?.code).toBe(
				"E_HANDSHAKE_TIMEOUT",
			);
		} finally {
			manager.close();
			serverManager.close();
		}
	}, 30_000);
});
