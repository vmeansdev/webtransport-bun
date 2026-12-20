// Run only in the isolated WT_PARK child. Keep the native reader outside
// facade teardown so the fault we observe comes from the bridge itself.
import assert from "node:assert/strict";
import {
	connect,
	createServer,
} from "../../packages/webtransport/src/index.js";
import { getNativeOrThrow } from "../../packages/webtransport/src/native/addon.js";
import {
	nextWithTimeout,
	readWithTimeout,
	withTimeout,
} from "../../packages/webtransport/test/helpers/harness.js";

assert.equal(process.env.WT_PARK, "1");
const proto = getNativeOrThrow().SessionHandle.prototype;
const batch = proto.readDatagramBatch;
const captured = Promise.withResolvers<typeof proto>();
proto.readDatagramBatch = function (this: typeof proto, max: number) {
	captured.resolve(this);
	return batch.call(this, max);
};
const server = createServer({
	host: "127.0.0.1",
	port: 0,
	tls: { certPem: "", keyPem: "" },
	onSession(session) {
		session.closed.catch(() => {});
		nextWithTimeout(
			session.incomingDatagrams()[Symbol.asyncIterator](),
			15000,
			"capture session",
		).catch(() => {});
	},
});
const client = await withTimeout(
	connect(`https://127.0.0.1:${server.address.port}`, {
		tls: { insecureSkipVerify: true },
	}),
	5000,
	"connect",
);
client.closed.catch(() => {});
const stream = await withTimeout(
	client.createUnidirectionalStream(),
	5000,
	"open",
);
stream.on("error", () => {});
stream.write(Buffer.from("x"));
const handle = await withTimeout(captured.promise, 5000, "session handle");
const recv = await withTimeout(handle.acceptUniStream(), 5000, "accept");
assert.ok(recv);
const reader = recv as unknown as ReadableStreamDefaultReader<unknown>;
const first: unknown = await readWithTimeout(reader, 5000, "first byte");
assert.ok(
	first instanceof Uint8Array && first.length === 1 && first[0] === 120,
);
const terminal = readWithTimeout(reader, 12000, "bridge abort");
const [fault] = await Promise.all([
	terminal,
	withTimeout(server.close(), 12000, "server close"),
]);
assert.equal(fault as unknown, "E_SESSION_CLOSED");
console.log("reader observed E_SESSION_CLOSED");
client.close();
