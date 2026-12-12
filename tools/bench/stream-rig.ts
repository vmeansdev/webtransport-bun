/**
 * Shared rig for the stream benchmarks (stream-bulk.ts) and the gated
 * fairness run (stream-fairness.ts): a server and a W3C client facade of
 * either engine on real loopback UDP, optionally through a forwarder that
 * caps the path at a byte rate by delaying packets (it never drops one).
 *
 * Run with WEBTRANSPORT_NATIVE_ADDON_PATH set when another tree's addon could
 * be loaded too: one process loading the addon from two paths crashes.
 */
import { execFileSync } from "node:child_process";
import { loadavg } from "node:os";
import { resolve } from "node:path";
import {
	connect as connectNative,
	createServer as createNativeServer,
	WebTransport,
} from "../../packages/webtransport/src/index.ts";
import {
	createServer,
	type PortableServer,
	type PortableServerSession,
} from "../../packages/webtransport/src/portable.ts";
import {
	connectWasm,
	WasmWebTransport,
} from "../../packages/webtransport/src/wasm/api.ts";
import { BunUdpTransport } from "../../packages/webtransport/src/wasm/transport/bun-udp.ts";
import { loadWasmModule } from "../../packages/webtransport/test/helpers/wasm-availability.ts";

export type Engine = "native" | "wasm";

export type BidiPair = {
	readable: ReadableStream<Uint8Array>;
	writable: WritableStream<Uint8Array>;
};

export type Client = {
	ready: Promise<unknown>;
	createBidirectionalStream(): Promise<BidiPair>;
	createUnidirectionalStream(): Promise<WritableStream<Uint8Array>>;
	close(): void;
};

export type Limits = Record<string, number>;

const ROOT = resolve(import.meta.dir, "../..");
const wasm = await loadWasmModule();
const cert = JSON.parse(
	wasm.wt_generate_cert("localhost", 14, Math.floor(Date.now() / 1000) - 60),
) as { certPem: string; keyPem: string; hashBase64: string };

export const sleep = (ms: number) =>
	new Promise<void>((done) => setTimeout(done, ms));

export function load1m(): number {
	return Number(loadavg()[0]?.toFixed(2));
}

/** `scripts/check-load.sh`: the load line, or a throw when the box is busy. */
export function checkLoad(): string {
	return execFileSync("bash", [resolve(ROOT, "scripts/check-load.sh")], {
		encoding: "utf8",
	}).trim();
}

export async function within<T>(
	promise: Promise<T>,
	ms: number,
	what: string,
): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			promise,
			new Promise<never>((_, reject) => {
				timer = setTimeout(
					() => reject(new Error(`timed out after ${ms} ms: ${what}`)),
					ms,
				);
			}),
		]);
	} finally {
		clearTimeout(timer);
	}
}

export type Throttle = {
	port: number;
	/** Longest time a packet waited in the forwarder, per direction. */
	maxDelayMs: { up: number; down: number };
	close(): void;
};

/**
 * One client's loopback path capped at `rate` bytes/s in each direction:
 * every packet leaves at the earliest time the rate allows, none is dropped,
 * so the queue (and the RTT) grows while the sender outruns the rate.
 */
export async function throttle(
	targetPort: number,
	rate: number,
): Promise<Throttle> {
	const maxDelayMs = { up: 0, down: 0 };
	const pacer = (dir: "up" | "down") => {
		let free = 0;
		return (bytes: number, send: () => void) => {
			const now = performance.now();
			free = Math.max(free, now) + (bytes / rate) * 1000;
			const delay = free - now;
			if (delay > maxDelayMs[dir]) maxDelayMs[dir] = delay;
			if (delay < 1) send();
			else setTimeout(send, delay);
		};
	};
	let closed = false;
	const up = pacer("up");
	const down = pacer("down");
	let peer: { port: number; address: string } | null = null;
	const back = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(_socket, data) {
				const copy = Buffer.from(data);
				down(copy.length, () => {
					if (peer && !closed) front.send(copy, peer.port, peer.address);
				});
			},
		},
	});
	const front = await Bun.udpSocket({
		hostname: "127.0.0.1",
		port: 0,
		socket: {
			data(_socket, data, port, address) {
				peer = { port, address };
				const copy = Buffer.from(data);
				up(copy.length, () => {
					if (!closed) back.send(copy, targetPort, "127.0.0.1");
				});
			},
		},
	});
	return {
		port: front.port,
		maxDelayMs,
		close() {
			closed = true;
			front.close();
			back.close();
		},
	};
}

export type Pair = {
	client: Client;
	/** The server's session for this client. */
	session: PortableServerSession;
	server: Pick<PortableServer, "close">;
	throttle: Throttle | null;
	close(): Promise<void>;
};

export type PairOptions = {
	server: Engine;
	client: Engine;
	serverLimits?: Limits;
	clientLimits?: Limits;
	/** Cap the path at this many bytes/s each way. */
	rate?: number;
	/** Serve native through the root createServer, which takes every limit
	 * (the portable server takes four). */
	rootNativeServer?: boolean;
};

export async function startPair(opts: PairOptions): Promise<Pair> {
	const cleanup: (() => unknown)[] = [];
	let resolveSession: (s: PortableServerSession) => void = () => {};
	const sessionP = new Promise<PortableServerSession>((r) => {
		resolveSession = r;
	});
	const onSession = (s: PortableServerSession) => resolveSession(s);
	const tls = { certPem: cert.certPem, keyPem: cert.keyPem };
	const serverLimits = opts.serverLimits ? { limits: opts.serverLimits } : {};
	let server: Pick<PortableServer, "close">;
	let port: number;
	if (opts.server === "native" && opts.rootNativeServer) {
		const root = createNativeServer({
			host: "127.0.0.1",
			port: 0,
			...serverLimits,
			tls,
			onSession: (s) => onSession(s as unknown as PortableServerSession),
		});
		server = root;
		port = root.address.port;
	} else if (opts.server === "native") {
		let portable: PortableServer;
		portable = await createServer({
			host: "127.0.0.1",
			port: 0,
			...serverLimits,
			backend: "native",
			tls,
			onSession,
		});
		server = portable;
		port = portable.address.port;
	} else {
		const udp = await BunUdpTransport.bind("127.0.0.1", 0);
		port = udp.localPort as number;
		server = await createServer({
			host: "127.0.0.1",
			port,
			...serverLimits,
			backend: "wasm",
			tls,
			wasmModule: wasm,
			wasmBind: async () => udp,
			onSession,
		});
	}
	const path = opts.rate ? await throttle(port, opts.rate) : null;
	if (path) cleanup.push(() => path.close());
	const target = path ? path.port : port;
	const clientLimits = opts.clientLimits ? { limits: opts.clientLimits } : {};
	let client: Client;
	if (opts.client === "native") {
		const root = await within(
			connectNative(`https://127.0.0.1:${target}`, {
				tls: { insecureSkipVerify: true },
				...clientLimits,
			}),
			10_000,
			"native connect",
		);
		client = new WebTransport(root) as unknown as Client;
	} else {
		const udp = await BunUdpTransport.bind("127.0.0.1", 0);
		const { session, manager } = await within(
			connectWasm(
				wasm,
				udp,
				"localhost",
				"127.0.0.1:0",
				`127.0.0.1:${target}`,
				{ certHashBase64: cert.hashBase64, ...clientLimits },
			),
			10_000,
			"wasm connect",
		);
		cleanup.push(() => manager.close());
		cleanup.push(() => udp.close());
		client = new WasmWebTransport(session) as unknown as Client;
	}
	await within(client.ready, 10_000, "client ready");
	const session = await within(sessionP, 10_000, "server session");
	return {
		client,
		session,
		server,
		throttle: path,
		async close() {
			try {
				client.close();
			} catch {}
			for (const c of cleanup.reverse()) {
				try {
					await c();
				} catch {}
			}
			await within(server.close(), 10_000, "server close").catch(() => {});
		},
	};
}

export type ErrorShape = { code: string | null; message: string };

export function errorShape(error: unknown): ErrorShape {
	const e = error as { code?: unknown; message?: unknown } | null;
	return {
		code: typeof e?.code === "string" ? e.code : null,
		message: String(e?.message ?? error).slice(0, 120),
	};
}
