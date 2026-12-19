// Worker for the teardown smoke: starts a native server, reports its port and
// idles until the parent terminates it without closing the server.
import { createServer } from "@webtransport-bun/webtransport";

const server = createServer({
	host: "127.0.0.1",
	port: 0,
	tls: { certPem: "", keyPem: "" },
	onSession: () => {},
});
const message = { port: server.address.port };
if (typeof self !== "undefined" && typeof self.postMessage === "function") {
	self.postMessage(message);
} else {
	const { parentPort } = await import("node:worker_threads");
	parentPort.postMessage(message);
}
