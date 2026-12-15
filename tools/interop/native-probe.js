// Runs in the browser itself. Each scenario has a hard deadline, including FIN.
export async function probe(url, pin) {
	const steps = [];
	async function step(name, work) {
		let timer;
		try {
			const value = await Promise.race([
				work(),
				new Promise((_, reject) => {
					timer = setTimeout(
						() => reject(new Error(name + " timed out")),
						8000,
					);
				}),
			]);
			steps.push(name);
			return value;
		} finally {
			clearTimeout(timer);
		}
	}
	function dial(hash) {
		const wt = new WebTransport(
			url,
			hash
				? { serverCertificateHashes: [{ algorithm: "sha-256", value: hash }] }
				: {},
		);
		wt.closed.catch(() => {});
		return wt;
	}
	const hash = pin ? Uint8Array.from(atob(pin), (x) => x.charCodeAt(0)) : null;
	const wt = dial(hash);
	const bytes = crypto.getRandomValues(new Uint8Array(67));
	function equal(data) {
		if (data.length !== bytes.length || bytes.some((v, i) => v !== data[i]))
			throw new Error("echo mismatch");
	}
	async function write(stream) {
		const writer = stream.getWriter();
		await writer.write(bytes.slice());
		await writer.close();
	}
	async function read(stream) {
		const reader = stream.getReader();
		const received = [];
		while (received.length <= bytes.length) {
			const result = await reader.read();
			if (result.done) {
				equal(received);
				return;
			}
			received.push(...result.value);
		}
		throw new Error("trailing bytes");
	}
	try {
		await step("ready", () => wt.ready);
		await step("datagram", async () => {
			const reader = wt.datagrams.readable.getReader();
			await (wt.datagrams.createWritable?.() ?? wt.datagrams.writable)
				.getWriter()
				.write(bytes.slice());
			const result = await reader.read();
			if (result.done) throw new Error("missing datagram");
			equal(result.value);
		});
		await step("bidi-fin", async () => {
			const pair = await wt.createBidirectionalStream();
			await write(pair.writable);
			await read(pair.readable);
		});
		await step("uni-fin", async () => {
			await write(await wt.createUnidirectionalStream());
			const result = await wt.incomingUnidirectionalStreams.getReader().read();
			if (result.done) throw new Error("missing uni");
			await read(result.value);
		});
		await step("closed", () => {
			wt.close();
			return wt.closed;
		});
	} finally {
		wt.close();
	}
	if (hash) {
		hash[0] ^= 1;
		await step("wrong-pin", async () => {
			const bad = dial(hash);
			try {
				await bad.ready;
			} catch (err) {
				if (err.name !== "WebTransportError") throw err;
				return;
			}
			bad.close();
			throw new Error("accepted wrong pin");
		});
	}
	return steps;
}
