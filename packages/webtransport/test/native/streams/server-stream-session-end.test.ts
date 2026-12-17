/**
 * Session end versus the server's W3C-shaped incoming stream readables.
 *
 * A stream whose session ended before it reached a real native EOF must error
 * its readable with E_SESSION_CLOSED (never close it as if the peer had
 * finished), and bytes already received stay readable before the error. Each
 * variant runs in a fresh process, with the cross-stream read group on and
 * off, because the knob is resolved once per process.
 */

import { describe, expect, it } from "bun:test";
import { generateCertForNames } from "../../helpers/certs.js";
import { childResult, runChild } from "../../helpers/child.js";

type Variant =
	| "bidi-client-close"
	| "uni-client-close"
	| "bidi-server-close"
	| "uni-buffered-after-close"
	| "uni-late-read"
	| "uni-fin-control"
	| "uni-fin-buffered-control"
	| "uni-cancel-control";

type Outcome = {
	reads: string[];
	streamsActive: number;
	group: { active: boolean; enabled: boolean };
};

const BODY = `
const childWait = await import(${JSON.stringify(new URL("../../helpers/harness.ts", import.meta.url).href)});
const { __TESTING__ } = await import(INTERNAL_MODULE);
const { createServer, WebTransport, WebTransportError } = await import(PUBLIC_MODULE);
const cfg = JSON.parse(process.env.WT_CASE as string);
// The timer is cleared once p settles: a pending one would hold the child
// open for its full length after the work is done.
const within = <T,>(p: Promise<T>, ms: number, label: string): Promise<T> => {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const timeout = new Promise<never>((_, reject) => {
		timer = setTimeout(() => reject(new Error("timeout: " + label)), ms);
	});
	return Promise.race([p, timeout]).finally(() => clearTimeout(timer));
};
const bidi = cfg.variant.startsWith("bidi");
let session: any;
let gotStream!: (s: any) => void;
const streamArrived = new Promise<any>((r) => {
	gotStream = r;
});
const server = createServer({
	port: 0,
	host: "127.0.0.1",
	tls: { certPem: cfg.certPem, keyPem: cfg.keyPem },
	onSession: async (s: any) => {
		session = s;
		const src = bidi ? s.incomingBidirectionalStreams : s.incomingUnidirectionalStreams;
		const r = src.getReader();
		const { value } = await childWait.readWithTimeout(r, 30000, "child pull");
		gotStream(bidi ? value.readable : value);
	},
});
const reads: string[] = [];
const step = async (reader: ReadableStreamDefaultReader<Uint8Array>) => {
	if(reads.length>=2)throw new Error("unexpected additional read");
	try {
		const { done, value } = await within(childWait.readWithTimeout(reader, 30000, "child pull"), 5000, "server read");
		if(!done && value.some((byte:number)=>byte!==0))throw new Error("setup payload must match");
		reads.push(done ? "done" : "data(" + value!.byteLength + ")");
		return done;
	} catch (e: any) {
		if(!(e instanceof WebTransportError)) throw e;
		reads.push("error:" + (e?.code ?? String(e)));
		return true;
	}
};
try {
	const client = new WebTransport("https://127.0.0.1:" + server.address.port + "/x", {
		tls: { insecureSkipVerify: true },
	});
	await within(client.ready, 5000, "client ready");
	let writer: any;
	if (bidi) writer = (await client.createBidirectionalStream()).writable.getWriter();
	else writer = (await client.createUnidirectionalStream()).getWriter();
	await within(writer.write(new Uint8Array(44)), 5000, "client write");
	const readable = await within(streamArrived, 5000, "stream arrival");
	const reader = readable.getReader();
	const v = cfg.variant;
	const endSession = async () => {
		if (v === "bidi-server-close") await session.close({code:4002,reason:"server"});
		else await client.close({closeCode:4001,reason:"client"});
		const end = await within(session.closed, 5000, "session.closed") as any;
		const serverFirst = v === "bidi-server-close";
		if(end.code !== (serverFirst ? 4002 : 4001) || end.reason !== (serverFirst?"server":"client"))
			throw new Error("session close initiator must match scenario");
	};
	if (v === "uni-buffered-after-close") {
		await Bun.sleep(100);
		await endSession();
		while (!(await step(reader))) {}
	} else if (v === "uni-late-read") {
		await endSession();
		// Long after the close the stream is released: the late read must still
		// error, never close as if the peer had finished.
		const start = performance.now();
		await Bun.sleep(500);
		if(performance.now()-start < 450) throw new Error("late read timing premise");
		while (!(await step(reader))) {}
	} else if (v === "uni-fin-control") {
		await writer.close();
		while (!(await step(reader))) {}
		await endSession();
	} else if (v === "uni-fin-buffered-control") {
		await writer.close();
		await within(writer.closed, 1000, "FIN must be observed before unread close");
		await Bun.sleep(200);
		await endSession();
		while (!(await step(reader))) {}
	} else if (v === "uni-cancel-control") {
		await step(reader);
		await within(reader.cancel(), 5000, "cancel");
		await within(reader.closed, 1000, "reader was actually canceled");
		reads.push("cancelled");
		await endSession();
	} else {
		await step(reader);
		await endSession();
		await step(reader);
	}
	// A stream that errored or ended released its native handle.
	const deadline = Date.now() + 3000;
	while (server.metricsSnapshot().streamsActive !== 0 && Date.now() < deadline)
		await Bun.sleep(50);
	report({ reads, group: __TESTING__.readGroupConfigForTests(), streamsActive: server.metricsSnapshot().streamsActive });
} finally {
	await within(server.close(), 5000, "server close").catch((cause) => { throw new Error("server cleanup must succeed", {cause}); });
}
`;

async function run(variant: Variant, readGroup: "0" | "1"): Promise<Outcome> {
	const cert = generateCertForNames(["localhost", "127.0.0.1"]);
	if (!cert) throw new Error("certificate generation failed");
	try {
		const out = await runChild(
			BODY,
			{
				WEBTRANSPORT_STREAM_READ_GROUP: readGroup,
				WT_CASE: JSON.stringify({
					variant,
					certPem: cert.certPem,
					keyPem: cert.keyPem,
				}),
			},
			40_000,
		);
		const result = childResult(out) as Outcome;
		expect(
			result.group,
			"requested and effective read-group selection",
		).toMatchObject({ enabled: readGroup === "1", active: readGroup === "1" });
		expect(result.streamsActive, "all variants release stream slot").toBe(0);
		return result;
	} finally {
		cert.cleanup();
	}
}

describe.each([
	["read group on", "1"],
	["read group off", "0"],
] as const)("server stream readable at session end (%s)", (_name, rg) => {
	it("bidi: errors after the first chunk when the client closes", async () => {
		expect((await run("bidi-client-close", rg)).reads).toEqual([
			"data(44)",
			"error:E_SESSION_CLOSED",
		]);
	}, 60_000);

	it("uni: errors after the first chunk when the client closes", async () => {
		expect((await run("uni-client-close", rg)).reads).toEqual([
			"data(44)",
			"error:E_SESSION_CLOSED",
		]);
	}, 60_000);

	it("bidi: errors after the first chunk when the server closes the session", async () => {
		expect((await run("bidi-server-close", rg)).reads).toEqual([
			"data(44)",
			"error:E_SESSION_CLOSED",
		]);
	}, 60_000);

	it("uni: a first read after the close errors (unread bytes are discarded), never a clean EOF", async () => {
		const out = await run("uni-buffered-after-close", rg);
		expect(out.reads).toEqual(["error:E_SESSION_CLOSED"]);
		expect(out.streamsActive).toBe(0);
	}, 60_000);

	it("uni: a read long after the close errors, never a clean EOF, and the stream is released", async () => {
		const out = await run("uni-late-read", rg);
		expect(out.reads).toEqual(["error:E_SESSION_CLOSED"]);
		expect(out.streamsActive).toBe(0);
	}, 60_000);

	it("control: a stream read to its FIN then closed reads clean EOF", async () => {
		expect((await run("uni-fin-control", rg)).reads).toEqual([
			"data(44)",
			"done",
		]);
	}, 60_000);

	it("a FIN'd stream not read before the session closed errors, never a clean EOF", async () => {
		expect((await run("uni-fin-buffered-control", rg)).reads).toEqual([
			"error:E_SESSION_CLOSED",
		]);
	}, 60_000);

	it("control: a local cancel still resolves", async () => {
		expect((await run("uni-cancel-control", rg)).reads).toEqual([
			"data(44)",
			"cancelled",
		]);
	}, 60_000);
});
