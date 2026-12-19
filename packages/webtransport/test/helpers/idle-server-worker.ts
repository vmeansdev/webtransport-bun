/**
 * Test worker: starts a native server, closes it first when asked, reports
 * its port and then idles, its event loop free, until the parent terminates
 * it.
 */

declare var self: Worker;

self.onmessage = async (event: MessageEvent) => {
	const { close } = event.data as { close: boolean };
	const { createServer } = await import("../../src/index.js");
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
	});
	if (close) await server.close();
	postMessage({ port: server.address.port });
};
