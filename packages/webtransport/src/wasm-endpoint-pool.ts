// Endpoint-level client pool for the wasm backend (docs/SPEC.md "Pooling
// Semantics (allowPooling)"). Pools `WasmTransportManager` instances (UDP
// socket + TLS config) keyed by compatibility dimensions; each connect still
// opens its own QUIC connection (Endpoint pooling, not connection/session
// pooling).
//
// Ownership: a pooled manager owns the transport it was created with and
// closes it when the manager closes (explicitly, on eviction, or on reset).
// Each pool user holds a lease; eviction never touches a manager that has a
// lease or a live session.

import type { WasmTransportManager } from "./backend.js";
import { E_LIMIT_EXCEEDED, WebTransportError } from "./errors.js";
import type { WebTransportCongestionControl } from "./types.js";

/** Dimensions that must match for two connects to share a pooled endpoint. */
export type WasmPoolKeyInput = {
	scheme: string;
	host: string;
	port: number;
	serverName?: string;
	requireUnreliable?: boolean;
	congestionControl?: WebTransportCongestionControl;
	/** e.g. `"accept-any"` or the pinned `certHashBase64`. */
	tlsFingerprint: string;
	/** Everything below shapes the endpoint itself; pass effective (normalised) values. */
	peerAddr?: string;
	addr?: string;
	limits?: object;
	rateLimits?: object;
	wtMaxSessions?: number;
	qpackMaxTableCapacity?: number;
	qpackBlockedStreams?: number;
	enable0Rtt?: boolean;
	shareProcess0RttTicketStore?: boolean;
	/** Ticket-store host; participates by object identity. */
	ticketStore?: object | null;
};

const ticketStoreIds = new WeakMap<object, number>();
let nextTicketStoreId = 1;

function ticketStoreId(store: object | null | undefined): number {
	if (!store) return 0;
	let id = ticketStoreIds.get(store);
	if (id === undefined) {
		id = nextTicketStoreId++;
		ticketStoreIds.set(store, id);
	}
	return id;
}

/** SHA-256 identity for a custom CA bundle, used as a pool trust-domain key. */
export async function wasmCaFingerprint(caPem: string): Promise<string> {
	const digest = await globalThis.crypto.subtle.digest(
		"SHA-256",
		new TextEncoder().encode(caPem),
	);
	return Array.from(new Uint8Array(digest), (byte) =>
		byte.toString(16).padStart(2, "0"),
	).join("");
}

/** Stable string key for {@link WasmPoolKeyInput}, safe as a Map key. */
export function wasmPoolKey(input: WasmPoolKeyInput): string {
	return [
		input.scheme,
		input.host,
		input.port,
		input.serverName ?? input.host,
		input.requireUnreliable === true,
		input.congestionControl ?? "default",
		input.tlsFingerprint,
		input.peerAddr ?? "",
		input.addr ?? "",
		JSON.stringify(input.limits ?? null),
		JSON.stringify(input.rateLimits ?? null),
		input.wtMaxSessions ?? "",
		input.qpackMaxTableCapacity ?? 0,
		input.qpackBlockedStreams ?? 0,
		input.enable0Rtt === true,
		input.shareProcess0RttTicketStore === true,
		ticketStoreId(input.ticketStore),
	].join("|");
}

export type WasmPoolMetrics = {
	hits: number;
	misses: number;
	evictions: number;
	/** Number of endpoints currently resident in the pool. */
	size: number;
};

const DEFAULT_MAX_POOL_SIZE = 32;
let maxPoolSize = DEFAULT_MAX_POOL_SIZE;

type PoolEntry = { manager: WasmTransportManager; leases: number };

const pool = new Map<string, PoolEntry>();
let hits = 0;
let misses = 0;
let evictions = 0;

function isBusy(entry: PoolEntry): boolean {
	return entry.leases > 0 || entry.manager.activeSessionCount > 0;
}

function closeQuietly(manager: WasmTransportManager): void {
	try {
		manager.close().catch(() => {});
	} catch {
		/* best-effort */
	}
}

/**
 * Look up the pooled endpoint for `key` and take a lease on it; release it
 * with {@link wasmPoolRelease}. A closed or closing manager is dropped, never
 * handed out. On a hit the entry moves to most-recently-used (Map insertion
 * order backs the LRU eviction in {@link wasmPoolMakeRoom}).
 */
export function wasmPoolTake(key: string): WasmTransportManager | undefined {
	const entry = pool.get(key);
	if (entry !== undefined && entry.manager.isClosed) {
		pool.delete(key);
	}
	const live = pool.get(key);
	if (live === undefined) {
		misses++;
		return undefined;
	}
	hits++;
	live.leases++;
	pool.delete(key);
	pool.set(key, live);
	return live.manager;
}

/**
 * Make room for one more endpoint: drop closed entries, then evict idle ones
 * least-recently-used first. Throws `E_LIMIT_EXCEEDED` when the pool is full
 * of busy managers (a lease or a live session); call before creating the
 * manager so nothing needs unwinding.
 */
export function wasmPoolMakeRoom(): void {
	for (const [key, entry] of pool) {
		if (entry.manager.isClosed) pool.delete(key);
	}
	while (pool.size >= maxPoolSize) {
		let victimKey: string | undefined;
		for (const [key, entry] of pool) {
			if (!isBusy(entry)) {
				victimKey = key;
				break;
			}
		}
		if (victimKey === undefined) {
			throw new WebTransportError(
				E_LIMIT_EXCEEDED,
				`${E_LIMIT_EXCEEDED}: wasm client pool is full of endpoints in use (${maxPoolSize})`,
			);
		}
		const victim = pool.get(victimKey);
		pool.delete(victimKey);
		evictions++;
		if (victim) closeQuietly(victim.manager);
	}
}

/**
 * Insert a freshly created endpoint (call after {@link wasmPoolMakeRoom} and a
 * {@link wasmPoolTake} miss). The caller holds the first lease. The entry
 * removes itself when the manager closes.
 */
export function wasmPoolPut(key: string, manager: WasmTransportManager): void {
	const entry: PoolEntry = { manager, leases: 1 };
	pool.set(key, entry);
	manager.onClosed(() => {
		if (pool.get(key) === entry) pool.delete(key);
	});
}

/** Give back a lease taken by {@link wasmPoolTake} or {@link wasmPoolPut}. */
export function wasmPoolRelease(manager: WasmTransportManager): void {
	for (const entry of pool.values()) {
		if (entry.manager === manager) {
			if (entry.leases > 0) entry.leases--;
			return;
		}
	}
}

/** Client pool metrics (hits, misses, evictions). Mirrors native `clientPoolMetricsSnapshot`. */
export function wasmClientPoolMetricsSnapshot(): WasmPoolMetrics {
	return { hits, misses, evictions, size: pool.size };
}

/** Test-only: lower the pool cap; `undefined` restores the default. */
export function __setWasmClientPoolLimitForTests(
	limit: number | undefined,
): void {
	maxPoolSize = limit ?? DEFAULT_MAX_POOL_SIZE;
}

/** Test-only: close every pooled endpoint and reset counters to a clean slate. */
export function __resetWasmClientPoolForTests(): void {
	const entries = [...pool.values()];
	pool.clear();
	for (const entry of entries) closeQuietly(entry.manager);
	hits = 0;
	misses = 0;
	evictions = 0;
}
