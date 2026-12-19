/**
 * Test worker: starts a native server, closes it first when asked (or only
 * starts closing it, leaving the close in flight), reports its port and then
 * idles, its event loop free, until the parent terminates it.
 */

declare var self: Worker;

self.onmessage = async (event: MessageEvent) => {
	const { close, inFlight } = event.data as {
		close: boolean;
		inFlight?: boolean;
	};
	const { createServer } = await import("../../src/index.js");
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
	});
	if (close) await server.close();
	if (inFlight) server.close().catch(() => {});
	postMessage({ port: server.address.port });
};
