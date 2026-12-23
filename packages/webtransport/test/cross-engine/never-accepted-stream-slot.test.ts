/**
 * A peer bidi stream holds one of the server session's
 * `maxStreamsPerSessionBidi` slots until the application has taken it and
 * both halves are done (docs/SPEC.md, "Every stream must be finished by the
 * application"). One the application never accepts keeps its slot however the
 * peer ends it, finished, reset or stopped, on both engines: it waits for the
 * application with what the peer sent. Each case ends the client's first
 * stream under a cap of one, then opens a second with `waitUntilAvailable`
 * and writes on it. The slot is back if the second stream is taken; while it
 * is held, a wasm client of a wasm server (which honours the server's
 * WebTransport stream credit) waits and times out at the open, and every pair
 * with a native end opens and is refused with STOP_SENDING 0
 * (docs/PARITY_MATRIX.md, "WebTransport stream credit (`WT_MAX_STREAMS`)").
 */
import { describe, expect, test } from "bun:test";
import { WebTransport, WebTransportError } from "../../src/index.js";
import {
	createServer,
	type PortableServerSession,
} from "../../src/portable.js";
import { connectWasm, WasmWebTransport } from "../../src/wasm/api.js";
import { BunUdpTransport } from "../../src/wasm/transport/bun-udp.js";
import {
	readWithTimeout,
	sleep,
	waitFor,
	withTimeout,
} from "../helpers/harness.js";
import { loadWasmModule, wasmAvailable } from "../helpers/wasm-availability.js";

type Engine = "native" | "wasm";
type Ending = "finish+stop" | "reset+stop";

const ENGINES: Engine[] = ["native", "wasm"];
const WAIT_MS = 5000;
const BACKPRESSURE_MS = 1500;

const wasm = wasmAvailable ? await loadWasmModule() : null;
const cert = wasm
	? (JSON.parse(
			wasm.wt_generate_cert(
				"localhost",
				14,
				Math.floor(Date.now() / 1000) - 60,
			),
		) as { certPem: string; keyPem: string; hashBase64: string })
	: null;

/** Accept the session's first bidi stream and read it to its end, bounded. */
async function acceptAndDrain(session: PortableServerSession, ending: Ending) {
	const incoming = session.incomingBidirectionalStreams.getReader();
	const next = await readWithTimeout(incoming, WAIT_MS, "accept");
	incoming.releaseLock();
	if (next.done) throw new Error("session ended before stream acceptance");
	const reader = next.value.readable.getReader();
	const bytes: number[] = [];
	try {
		for (let i = 0; i < 3; i++) {
			const next = await readWithTimeout(reader, WAIT_MS, "server read");
			if (next.done) {
				expect(ending, "reset must reach the first stream").toBe("finish+stop");
				expect(bytes, "first slot must deliver its byte").toEqual([1]);
				return;
			}
			bytes.push(...next.value);
		}
		throw new Error("first stream did not finish");
	} catch (error) {
		if (ending !== "reset+stop" || !(error instanceof WebTransportError))
			throw error;
		expect(error).toMatchObject({ code: "E_STREAM_RESET", streamErrorCode: 5 });
	} finally {
		reader.releaseLock();
	}
}

async function openClient(
	engine: Engine,
	port: number,
	cleanups: (() => unknown)[],
) {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const limits = { backpressureTimeoutMs: BACKPRESSURE_MS };
	if (engine === "native") {
		const wt = new WebTransport(`https://127.0.0.1:${port}`, {
			serverCertificateHashes: [
				{
					algorithm: "sha-256",
					value: Buffer.from(cert.hashBase64, "base64"),
				},
			],
			limits,
		});
		cleanups.push(() => wt.close());
		await withTimeout(wt.ready, WAIT_MS, "native client ready");
		return wt;
	}
	const udp = await BunUdpTransport.bind("127.0.0.1", 0);
	cleanups.push(() => udp.close?.());
	const { session, manager } = await withTimeout(
		connectWasm(wasm, udp, "localhost", "127.0.0.1:0", `127.0.0.1:${port}`, {
			certHashBase64: cert.hashBase64,
			limits,
		}),
		WAIT_MS,
		"wasm client connect",
	);
	cleanups.push(() => manager.close());
	const wt = new WasmWebTransport(session);
	cleanups.push(() => wt.close());
	await withTimeout(wt.ready, WAIT_MS, "wasm client ready");
	return wt;
}

async function run(
	client: Engine,
	server: Engine,
	ending: Ending,
	accept: boolean,
): Promise<string> {
	if (!wasm || !cert) throw new Error("wasm pkg unavailable");
	const cleanups: (() => unknown)[] = [];
	// Kept referenced for the whole case: a collected session would end it.
	const sessions: PortableServerSession[] = [];

	try {
		const udp =
			server === "wasm" ? await BunUdpTransport.bind("127.0.0.1", 0) : null;
		const srv = await createServer({
			host: "127.0.0.1",
			port: udp ? (udp.localPort as number) : 0,
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			limits: {
				maxStreamsPerSessionBidi: 1,
				backpressureTimeoutMs: BACKPRESSURE_MS,
			},
			onSession: (s) => {
				sessions.push(s);
			},
			...(udp
				? {
						backend: "wasm" as const,
						wasmModule: wasm,
						wasmBind: async () => udp,
					}
				: { backend: "native" as const }),
		});
		cleanups.push(() => withTimeout(srv.close(), WAIT_MS, "server close"));
		const wt = await openClient(client, srv.address.port as number, cleanups);
		const first = await withTimeout(
			wt.createBidirectionalStream(),
			WAIT_MS,
			"first open",
		);
		const writer = first.writable.getWriter();
		await withTimeout(writer.write(Uint8Array.of(1)), WAIT_MS, "first write");
		// A resolved write only proves local admission. A reset can otherwise
		// overtake the stream header before the server allocates the slot.
		const session = await waitFor(
			() => sessions[0],
			(s) => s?.metricsSnapshot().streamsActive === 1,
			WAIT_MS,
			10,
			"first stream occupies the server slot",
		);
		if (!session) throw new Error("missing server session");
		await withTimeout(
			ending === "finish+stop" ? writer.close() : writer.abort(5),
			WAIT_MS,
			"first end",
		);
		const firstReader = first.readable.getReader();
		await withTimeout(firstReader.cancel(), WAIT_MS, "first cancel");
		expect(
			await Promise.race([
				firstReader.closed.then(() => true),
				sleep(50).then(() => false),
			]),
			"cancel the first receive half",
		).toBe(true);
		firstReader.releaseLock();
		if (accept) {
			await withTimeout(
				acceptAndDrain(session, ending),
				WAIT_MS,
				"server drain",
			);
			await waitFor(
				() => session.metricsSnapshot().streamsActive,
				(n) => n === 0,
				WAIT_MS,
				10,
				"first slot released",
			);
		}
		let second: Awaited<ReturnType<typeof wt.createBidirectionalStream>>;
		try {
			second = await withTimeout(
				wt.createBidirectionalStream({ waitUntilAvailable: true }),
				WAIT_MS,
				"second open",
			);
		} catch (error) {
			const timeout = error;
			expect(
				timeout,
				"open wait must reject with typed timeout",
			).toBeInstanceOf(WebTransportError);
			expect(session.metricsSnapshot().streamsActive).toBe(1);
			await withTimeout(
				acceptAndDrain(session, ending),
				WAIT_MS,
				"inspect held stream",
			);
			return `open ${(timeout as WebTransportError).code}`;
		}
		const w2 = second.writable.getWriter();
		if (accept) {
			await withTimeout(w2.write(Uint8Array.of(2)), WAIT_MS, "second write");
			const incoming = session.incomingBidirectionalStreams.getReader();
			const accepted = await readWithTimeout(
				incoming,
				WAIT_MS,
				"second accept",
			);
			incoming.releaseLock();
			if (accepted.done) throw new Error("session ended before second accept");
			const data = await readWithTimeout(
				accepted.value.readable.getReader(),
				WAIT_MS,
				"second payload",
			);
			expect(data.value, "second payload").toEqual(Uint8Array.of(2));
			return "taken";
		}
		try {
			for (let i = 0; i < 25; i++) {
				await withTimeout(w2.write(Uint8Array.of(i)), WAIT_MS, "second write");
				await sleep(20);
			}
		} catch (error) {
			const e = error as WebTransportError;
			expect(
				e,
				"STOP must be a typed refusal with numeric code",
			).toBeInstanceOf(WebTransportError);
			expect(e.streamErrorCode).toBe(0);
			expect(session.metricsSnapshot().streamsActive).toBe(1);
			await withTimeout(
				acceptAndDrain(session, ending),
				WAIT_MS,
				"inspect held stream",
			);
			return `write ${e.code ?? String(error)} ${String(e.streamErrorCode)}`;
		}
		return "no refusal observed";
	} finally {
		const errors: unknown[] = [];
		for (const fn of cleanups.reverse()) {
			try {
				await withTimeout(Promise.resolve(fn()), WAIT_MS, "cleanup");
			} catch (error) {
				errors.push(error);
			}
		}
		if (errors.length) throw new AggregateError(errors, "cleanup failed");
	}
}

const pairs = ENGINES.flatMap((client) =>
	ENGINES.map((server) => ({ client, server })),
);
const label = (p: { client: Engine; server: Engine }) =>
	`${p.client} client → ${p.server} server`;

function verifyPairs(results: Record<string, string>) {
	expect(Object.keys(results).sort(), "all four engine pairs required").toEqual(
		[
			"native client → native server",
			"native client → wasm server",
			"wasm client → native server",
			"wasm client → wasm server",
		],
	);
}
describe.skipIf(!wasmAvailable)("stream slot of a peer bidi stream", () => {
	for (const ending of ["finish+stop", "reset+stop"] as const) {
		test(`never accepted, the peer's ${ending} keeps it held`, async () => {
			const results: Record<string, string> = {};
			const want: Record<string, string> = {};
			for (const pair of pairs) {
				results[label(pair)] = await run(
					pair.client,
					pair.server,
					ending,
					false,
				);
				want[label(pair)] =
					pair.client === "wasm" && pair.server === "wasm"
						? "open E_BACKPRESSURE_TIMEOUT"
						: "write E_STOP_SENDING 0";
			}
			verifyPairs(results);
			expect(results).toStrictEqual(want);
		}, 60_000);
	}

	test("accepted and read to its end, the peer's finish+stop gives it back", async () => {
		const results: Record<string, string> = {};
		const want: Record<string, string> = {};
		for (const pair of pairs) {
			results[label(pair)] = await run(
				pair.client,
				pair.server,
				"finish+stop",
				true,
			);
			want[label(pair)] = "taken";
		}
		verifyPairs(results);
		expect(results).toStrictEqual(want);
	}, 60_000);
});
