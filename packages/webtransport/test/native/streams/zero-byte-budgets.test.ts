import { expect, it } from "bun:test";
import type { Writable } from "node:stream";
import {
	type ClientSession,
	connect,
	createServer,
	E_BACKPRESSURE_TIMEOUT,
	E_LIMIT_EXCEEDED,
	type ServerSession,
	WebTransportError,
} from "../../../src/index.js";
import {
	nextWithTimeout,
	readWithTimeout,
	withTimeout,
} from "../../helpers/harness.js";

const WAIT = 3000;

async function receiveAtServer(session: ServerSession) {
	const incoming = session.incomingUnidirectionalStreams.getReader();
	try {
		const stream = await readWithTimeout(incoming, WAIT, "server stream");
		if (stream.done) throw new Error("server stream ended before open");
		const reader = stream.value.getReader();
		try {
			const chunk = await readWithTimeout(reader, WAIT, "server payload");
			if (chunk.done) throw new Error("server stream ended before data");
			return Array.from(chunk.value);
		} finally {
			reader.releaseLock();
		}
	} finally {
		incoming.releaseLock();
	}
}

async function receiveAtClient(session: ClientSession) {
	const incoming = session
		.incomingUnidirectionalStreams()
		[Symbol.asyncIterator]();
	const stream = await nextWithTimeout(incoming, WAIT, "client stream");
	if (stream.done) throw new Error("client stream ended before open");
	try {
		const chunk = await withTimeout(
			new Promise<Uint8Array>((resolve, reject) => {
				stream.value.once("error", reject);
				stream.value.once("end", () =>
					reject(new Error("client stream ended before data")),
				);
				stream.value.once("data", resolve);
			}),
			WAIT,
			"client payload",
		);
		return Array.from(chunk);
	} finally {
		stream.value.destroy();
	}
}

async function refusal(
	result: Promise<unknown>,
	code: WebTransportError["code"],
) {
	const error: unknown = await result.then(
		() => null,
		(reason: unknown) => reason,
	);
	expect(error).toBeInstanceOf(WebTransportError);
	expect((error as WebTransportError).code).toBe(code);
}

for (const endpoint of ["server", "client"] as const) {
	for (const direction of ["send", "receive"] as const) {
		for (const [global, session] of [
			[0, 4],
			[4, 0],
			[0, 0],
			[1, 1],
		] as const) {
			it(`${endpoint} ${direction} with global ${global} and session ${session} byte caps`, async () => {
				const limits = {
					maxQueuedBytesGlobal: global,
					maxQueuedBytesPerSession: session,
					backpressureTimeoutMs: 150,
				};
				let accept!: (s: ServerSession) => void;
				const peer = new Promise<ServerSession>((resolve) => {
					accept = resolve;
				});
				const server = createServer({
					host: "127.0.0.1",
					port: 0,
					tls: { certPem: "", keyPem: "" },
					onSession: (session) => accept(session),
					...(endpoint === "server" ? { limits } : {}),
				});
				let client: ClientSession | undefined;
				let writer: Writable | undefined;
				try {
					client = await withTimeout(
						connect(`https://127.0.0.1:${server.address.port}`, {
							tls: {
								insecureSkipVerify: true,
								serverName: "stream-budget.test",
							},
							...(endpoint === "client" ? { limits } : {}),
						}),
						WAIT,
						"connect",
					);
					const remote = await withTimeout(peer, WAIT, "accept");
					const fromServer = (endpoint === "server") === (direction === "send");
					const sender = fromServer ? remote : client;
					const stream = await withTimeout(
						sender.createUnidirectionalStream(),
						WAIT,
						"open",
					);
					writer = stream;
					// A failed Node write also emits error after notifying the callback.
					stream.on("error", () => {});
					const write = withTimeout(
						new Promise<void>((resolve, reject) => {
							stream.write(Uint8Array.of(42), (err) =>
								err ? reject(err) : resolve(),
							);
						}),
						WAIT,
						"write",
					);
					const disabled = global === 0 || session === 0;
					if (disabled && direction === "send") {
						await refusal(write, E_LIMIT_EXCEEDED);
						return;
					}
					await write;
					const read = fromServer
						? receiveAtClient(client)
						: receiveAtServer(remote);
					if (disabled) await refusal(read, E_BACKPRESSURE_TIMEOUT);
					else expect(await read).toEqual([42]);
				} finally {
					writer?.destroy();
					client?.close();
					await withTimeout(server.close(), WAIT, "close");
				}
			}, 20000);
		}
	}
}
