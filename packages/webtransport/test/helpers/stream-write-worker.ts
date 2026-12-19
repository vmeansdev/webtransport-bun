/**
 * Test worker: runs a native server and a client to it, writes Buffer chunks
 * on a client stream until every write has completed, closes both and
 * reports how many writes completed. The addon was loaded first by the
 * parent, so this worker is not the environment napi-rs set up first.
 */

declare var self: Worker;

self.onmessage = async (event: MessageEvent) => {
	const { rounds, perRound } = event.data as {
		rounds: number;
		perRound: number;
	};
	const { connect, createServer } = await import("../../src/index.js");
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: () => {},
	});
	const session = await connect(`https://127.0.0.1:${server.address.port}/`, {
		tls: { insecureSkipVerify: true },
	});
	const stream = await session.createBidirectionalStream();
	stream.on("error", () => {});
	let completed = 0;
	const total = rounds * perRound;
	const allWritten = new Promise<void>((resolve) => {
		for (let round = 0; round < rounds; round++) {
			setTimeout(() => {
				for (let i = 0; i < perRound; i++)
					stream.write(Buffer.from("hello"), () => {
						if (++completed === total) resolve();
					});
			}, round);
		}
	});
	let timer: ReturnType<typeof setTimeout> | undefined;
	const deadline = new Promise<void>((resolve) => {
		timer = setTimeout(resolve, 10_000);
	});
	await Promise.race([allWritten, deadline]);
	stream.destroy();
	session.close();
	await Promise.race([server.close(), deadline]);
	clearTimeout(timer);
	postMessage({ completed, total });
};
