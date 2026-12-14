import { createServer, type ServerSession } from "../../src/index.js";
import { getNativeOrThrow } from "../../src/native/addon.js";
import { nextWithTimeout, withTimeout } from "./harness.js";
import { connectWithRetry, nextPort } from "./network.js";

// A child isolates process-wide runtime selection and native stderr.
const port = nextPort(27130, 700);
const peer = Promise.withResolvers<ServerSession>();
const server = createServer({
	host: "127.0.0.1",
	port,
	tls: { certPem: "", keyPem: "" },
	onSession: peer.resolve,
});
const client = await connectWithRetry(`https://127.0.0.1:${port}`, {
	tls: { insecureSkipVerify: true, serverName: "response.test" },
	limits: { maxStreamsPerSessionUni: 2, maxStreamsPerSessionBidi: 2 },
});
try {
	const session = await withTimeout(peer.promise, 3000, "server session");
	const outboundBi = await client.createBidirectionalStream();
	const outboundUni = await client.createUnidirectionalStream();
	outboundBi.write(Uint8Array.of(12));
	outboundUni.write(Uint8Array.of(13));
	const bi = client.incomingBidirectionalStreams()[Symbol.asyncIterator]();
	const uni = client.incomingUnidirectionalStreams()[Symbol.asyncIterator]();
	const incomingBi = await session.createBidirectionalStream();
	const incomingUni = await session.createUnidirectionalStream();
	incomingBi.write(Uint8Array.of(42));
	incomingUni.write(Uint8Array.of(43));
	const acceptedBi = await nextWithTimeout(bi, 3000, "accept bidi");
	const acceptedUni = await nextWithTimeout(uni, 3000, "accept uni");
	if (acceptedBi.done || acceptedUni.done)
		throw new Error("peer stream ended before accept");
	// Admission belongs to live handles. A collected uni stream can release
	// its slot before the next open, even without an explicit close.
	const held = [
		outboundBi,
		outboundUni,
		incomingBi,
		incomingUni,
		acceptedBi.value,
		acceptedUni.value,
	];
	Bun.gc(true);
	const denied = await Promise.allSettled([
		client.createBidirectionalStream(),
		client.createUnidirectionalStream(),
	]);
	for (const result of denied)
		if (
			result.status !== "rejected" ||
			result.reason?.code !== "E_LIMIT_EXCEEDED"
		)
			throw new Error("expected a stream limit rejection");
	if (held.some((stream) => stream.destroyed))
		throw new Error("stream closed before limit check");
	client.close();
	await withTimeout(session.closed, 3000, "session closed");
	console.log("accepted both, refused both, session closed");
} finally {
	client.close();
	await server.close();
}
const snapshot = getNativeOrThrow().nativeStreamHandlesSnapshot;
if (!snapshot) throw new Error("handle diagnostics unavailable");
for (let i = 0; i < 100 && snapshot().uniRecvHandlesLive !== 0; i++)
	await Bun.sleep(10);
if (snapshot().uniRecvHandlesLive !== 0)
	throw new Error("uni receive handle survived shutdown");
