import { expect, it } from "bun:test";
import { childResult, runChild } from "../helpers/child.js";

// Slot accounting is process-wide. Other suites must neither consume our
// permits nor observe the deliberately exhausted pool.
it("refuses the 1025th live native sink and returns permits after close", async () => {
	const result = childResult(
		await runChild(
			`
const { createServer, connect, openReadSink } = await import(PUBLIC_MODULE);
const sessions = [];
const server = createServer({
	host: "127.0.0.1",
	port: 0,
	tls: { certPem: "", keyPem: "" },
	limits: { maxStreamsPerSessionBidi: 2048, maxStreamsGlobal: 4096 },
	rateLimits: { streamsPerSec: 5000, streamsBurst: 5000 },
	onSession: (session) => sessions.push(session),
});
const makeClient = () =>
	connect("https://127.0.0.1:" + server.address.port, {
		tls: { insecureSkipVerify: true },
	});
const clients = [],
	streams = [],
	sinks = [];
const open = (stream) => openReadSink(stream, { ringBytes: 65536 });
const active = () => server.metricsSnapshot().sinksActive;
async function wait(n) {
	const deadline = Date.now() + 10000;
	while (active() !== n && Date.now() < deadline) await Bun.sleep(10);
	if (active() !== n) throw Error("expected " + n + " sinks, got " + active());
}
try {
	for (let i = 0; i < 1025; i++) {
		// Stay below the client stream limit while exhausting process-wide slots.
		if (i % 100 === 0) clients.push(await makeClient());
		const stream = await clients.at(-1).createBidirectionalStream();
		streams.push(stream);
		if (i < 1024) sinks.push(open(stream));
	}
	await wait(1024);
	let error;
	try {
		sinks.push(open(streams[1024]));
	} catch (e) {
		if (!(e instanceof Error) || Object.getPrototypeOf(e) !== Error.prototype) throw e;
		error = e.message;
	}
	const full = active();
	sinks.pop().close();
	await wait(1023);
	sinks.push(open(streams[1024]));
	await wait(1024);
	const restored = active();
	for (const sink of sinks.splice(0)) sink.close();
	await wait(0);
	report({ error, full, restored, final: active() });
} finally {
	for (const sink of sinks) sink.close();
	await Promise.all(clients.map((c) => c.close()));
	await server.close();
}
`,
			{},
			60000,
		),
	);
	expect(result).toEqual({
		error: expect.stringMatching(/^E_SINK_LIMIT(?=$|[:\s])/),
		full: 1024,
		restored: 1024,
		final: 0,
	});
}, 70000);
