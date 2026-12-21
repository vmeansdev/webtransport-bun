// Worker for the teardown smoke: starts a native server it leaves open and one
// whose close it leaves in flight, takes a client session to the parent's
// server, reports its server's port and idles until the parent terminates it.
import { connect, createServer } from "@webtransport-bun/webtransport";

const options = {
	host: "127.0.0.1",
	port: 0,
	tls: { certPem: "", keyPem: "" },
	onSession: () => {},
};

async function start({ parentPort }) {
	const server = createServer(options);
	globalThis.heldSession = await connect(`https://127.0.0.1:${parentPort}`, {
		tls: { insecureSkipVerify: true },
	});
	// Still draining when the parent terminates this worker.
	createServer(options)
		.close()
		.catch(() => {});
	return { port: server.address.port };
}

if (typeof self !== "undefined" && typeof self.postMessage === "function") {
	self.onmessage = async (event) => self.postMessage(await start(event.data));
} else {
	const { parentPort } = await import("node:worker_threads");
	parentPort.once("message", async (data) =>
		parentPort.postMessage(await start(data)),
	);
}
