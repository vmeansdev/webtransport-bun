import {
	normalizeWasmEndpointOptions,
	type WasmLimitsOptions,
	type WasmSession,
	type WasmStream,
	WasmTransportManager,
} from "../../src/wasm/api.js";
import type { WasmModule } from "../../src/wasm/endpoint/endpoint.js";
import type {
	UdpAddr,
	UdpTransport,
} from "../../src/wasm/transport/wasm-relay.js";
import { InMemoryRelay } from "../../src/wasm/transport/wasm-relay.js";
import { loadWasmModule, wasmAvailable } from "./wasm-availability.js";

export const noopWasm = {} as WasmModule;
// Soft-skip when pkg is absent (local `bun test packages/`). With
// WEBTRANSPORT_REQUIRE_WASM=1 the helper throws at import time instead.
export const wasm = wasmAvailable
	? await loadWasmModule()
	: (null as unknown as Awaited<ReturnType<typeof loadWasmModule>>);

export type TestReservation = {
	readonly bytes: number;
	readonly released: boolean;
	release(): boolean;
};

export function testReservation(bytes: number): TestReservation {
	let released = false;
	return {
		bytes,
		get released() {
			return released;
		},
		release() {
			if (released) return false;
			released = true;
			return true;
		},
	};
}

export function requireValue<T>(value: T | undefined, label: string): T {
	if (value === undefined) throw new Error(`${label} was not delivered`);
	return value;
}

export function trackedStreamCount(manager: WasmTransportManager): number {
	return (
		manager as unknown as {
			streamRegistry: { streams: Map<number, WasmStream> };
		}
	).streamRegistry.streams.size;
}

export function incomingQueueLength(session: WasmSession): number {
	return (
		session as unknown as {
			inbound: { incomingQueue: WasmStream[] };
		}
	).inbound.incomingQueue.length;
}

export function fakeManager(limits: WasmLimitsOptions = {}) {
	const errors: unknown[] = [];
	let writes = 0;
	const options = normalizeWasmEndpointOptions({ limits });
	const endpoint = {
		streamWrite() {
			writes += 1;
			return writes <= 100 ? 0 : -1;
		},
		waitForProgress() {
			return Bun.sleep(2);
		},
		streamPause() {},
		streamResume() {},
		streamFinish() {},
		streamReset() {},
		streamStop() {},
	};
	return {
		manager: {
			endpoint,
			options,
			_releaseStream() {},
			// No stream is registered here: no idle count, no cap reached.
			streamRegistry: { activeCount: () => 0, idleCount: () => 0 },
			_reportResourceError(error: unknown) {
				errors.push(error);
			},
			emitLog() {},
			_recordDatagramOut() {},
			_rejectDatagramWaiters() {},
			_recordDatagramIn() {},
			_recordDatagramDropped() {},
			metrics: { recordStreamWrite() {} },
		} as unknown as WasmTransportManager,
		errors,
	};
}

export function fakeModuleWithHostTokens(
	tokens: Set<number>,
	polledEvents: Uint8Array[] = [],
): WasmModule {
	const base = {
		wt_new_endpoint_with_options: () => JSON.stringify({ eid: 1 }),
		wt_connect: () => 1,
		wt_poll_transmits: () => new Uint8Array(),
		wt_poll_event: () => polledEvents.shift(),
		wt_next_timeout_ms: () => -1,
		wt_release_host_reservation: (_eid: number, token: number) =>
			tokens.delete(token),
		wt_governor_snapshot: () =>
			JSON.stringify({
				queuedBytesGlobal: tokens.size === 0 ? 0 : 4,
				hostTokensActive: tokens.size,
			}),
		wt_take_last_error: () => "",
		wt_max_datagram_size: () => 1200,
		wt_close_all() {},
		wt_close_endpoint() {},
	} satisfies Partial<WasmModule>;
	return new Proxy(base as unknown as WasmModule, {
		get(target, key) {
			return Reflect.get(target, key) ?? (() => 0);
		},
	});
}

export function fakeOperationModule(options: {
	connect?: number;
	openStream?: number;
	sendDatagram?: boolean;
	streamWrite?: number;
	lastError?: string;
}): WasmModule {
	let lastError = options.lastError ?? "";
	const base = {
		wt_new_endpoint_with_options: () => JSON.stringify({ eid: 1 }),
		wt_connect: () => options.connect ?? 1,
		wt_open_stream: () => options.openStream ?? 7,
		wt_send_datagram: () => options.sendDatagram ?? true,
		wt_stream_write: () => options.streamWrite ?? 1,
		wt_max_datagram_size: () => 1200,
		wt_take_last_error: () => {
			const value = lastError;
			lastError = "";
			return value;
		},
		wt_poll_transmits: () => new Uint8Array(),
		wt_poll_event: () => undefined,
		wt_next_timeout_ms: () => -1,
		wt_governor_snapshot: () => "{}",
		wt_close_all() {},
		wt_close_endpoint() {},
	} satisfies Partial<WasmModule>;
	return new Proxy(base as unknown as WasmModule, {
		get(target, key) {
			return Reflect.get(target, key) ?? (() => 0);
		},
	});
}

export function operationManager(module: WasmModule): WasmTransportManager {
	return WasmTransportManager.create(
		module,
		new InMemoryRelay().a,
		false,
		"127.0.0.1:5544",
		"127.0.0.1:4433",
		null,
		normalizeWasmEndpointOptions(),
	);
}

export function controlledFacadeSession() {
	let resolveClosed!: (info: { code?: number; reason?: string }) => void;
	let rejectClosed!: (error: Error) => void;
	const closed = new Promise<{ code?: number; reason?: string }>(
		(resolve, reject) => {
			resolveClosed = resolve;
			rejectClosed = reject;
		},
	);
	// Mirrors the real session: `draining` is pending until the peer sends
	// WT_DRAIN_SESSION or this side starts closing.
	let resolveDraining!: () => void;
	const draining = new Promise<void>((resolve) => {
		resolveDraining = resolve;
	});
	const session = {
		ready: Promise.resolve(),
		closed,
		draining,
		maxDatagramSize: 1200,
		onDatagram() {},
		onIncomingStream() {},
		sendDatagram: async () => {},
		drain: () => true,
		close() {
			resolveDraining();
			resolveClosed({ code: 0, reason: "local close" });
		},
	} as unknown as WasmSession;
	return { session, resolveClosed, rejectClosed, resolveDraining };
}

export async function settlesPromptly<T>(promise: Promise<T>): Promise<T> {
	return Promise.race([
		promise,
		Bun.sleep(100).then(() => {
			throw new Error("promise did not settle");
		}),
	]);
}

export function seededBytes(seed: number, length: number): Uint8Array {
	let state = seed >>> 0;
	const out = new Uint8Array(length);
	for (let i = 0; i < out.length; i++) {
		state ^= state << 13;
		state ^= state >>> 17;
		state ^= state << 5;
		out[i] = state & 0xff;
	}
	return out;
}

export async function realManagedPair(limits: WasmLimitsOptions) {
	const relay = new InMemoryRelay();
	const options = normalizeWasmEndpointOptions({ limits });
	let resolveServerSession!: (session: WasmSession) => void;
	const serverSessionPromise = new Promise<WasmSession>((resolve) => {
		resolveServerSession = resolve;
	});
	const serverManager = WasmTransportManager.create(
		wasm,
		relay.a,
		true,
		"127.0.0.1:4433",
		"127.0.0.1:5544",
		resolveServerSession,
		options,
	);
	const clientManager = WasmTransportManager.create(
		wasm,
		relay.b,
		false,
		"127.0.0.1:5544",
		"127.0.0.1:4433",
		null,
		options,
	);
	const clientSession = clientManager.connectClient("localhost");
	const serverSession = await Promise.race([
		serverSessionPromise,
		Bun.sleep(3_000).then(() => {
			throw new Error("server session timeout");
		}),
	]);
	await Promise.race([
		clientSession.ready,
		Bun.sleep(3_000).then(() => {
			throw new Error("client session timeout");
		}),
	]);
	return { serverManager, serverSession, clientManager, clientSession };
}

export async function waitForSnapshot(
	manager: WasmTransportManager,
	predicate: (
		snapshot: ReturnType<WasmTransportManager["resourceSnapshot"]>,
	) => boolean,
	label: string,
) {
	const deadline = Date.now() + 3_000;
	let snapshot = manager.resourceSnapshot();
	while (!predicate(snapshot) && Date.now() < deadline) {
		await Bun.sleep(5);
		snapshot = manager.resourceSnapshot();
	}
	if (!predicate(snapshot))
		throw new Error(`${label}: ${JSON.stringify(snapshot)}`);
	return snapshot;
}

export function droppableTransportPair() {
	let drop = false;
	let onA: ((data: Uint8Array, source: UdpAddr) => void) | undefined;
	let onB: ((data: Uint8Array, source: UdpAddr) => void) | undefined;
	const aSource: UdpAddr = { address: "127.0.0.1", port: 4433 };
	const bSource: UdpAddr = { address: "127.0.0.1", port: 5544 };
	const a: UdpTransport = {
		send(data) {
			if (!drop && onB) {
				const copy = data.slice();
				queueMicrotask(() => onB?.(copy, aSource));
			}
		},
		onPacket(callback) {
			onA = callback;
		},
	};
	const b: UdpTransport = {
		send(data) {
			if (!drop && onA) {
				const copy = data.slice();
				queueMicrotask(() => onA?.(copy, bSource));
			}
		},
		onPacket(callback) {
			onB = callback;
		},
	};
	return { a, b, setDrop: (value: boolean) => (drop = value) };
}
