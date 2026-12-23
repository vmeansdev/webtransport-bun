/**
 * The Bun package's side of crates/ffi/interop/peer.c, which says what the two
 * ask of each other.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
	createServer,
	type ServerSession,
	WebTransport,
	type WebTransportBidirectionalStream,
	WebTransportError,
} from "../packages/webtransport/src/index.ts";

const LIMIT_MS = 30_000;
const BULK = 2 * 1024 * 1024;
const text = (bytes: Uint8Array) => new TextDecoder().decode(bytes);
const bytes = (value: string) => new TextEncoder().encode(value);

function check(good: unknown, what: string): asserts good {
	if (!good) throw new Error(`interop: ${what}`);
}

async function within<T>(work: Promise<T>, what: string): Promise<T> {
	const late = Promise.withResolvers<never>();
	const timer = setTimeout(
		() => late.reject(new Error(`interop: no ${what} in time`)),
		LIMIT_MS,
	);
	try {
		return await Promise.race([work, late.promise]);
	} finally {
		clearTimeout(timer);
	}
}

async function all(stream: ReadableStream<Uint8Array>): Promise<Uint8Array> {
	const parts: Uint8Array[] = [];
	for await (const part of stream) parts.push(part);
	return Buffer.concat(parts);
}

async function failure(work: Promise<unknown>): Promise<WebTransportError> {
	const error = await work.then(
		() => undefined,
		(reason: unknown) => reason,
	);
	check(error instanceof WebTransportError, `got ${error}, not a failure`);
	return error;
}

const withCode = (streamErrorCode: number) =>
	new WebTransportError("E_STREAM_RESET", "asked to", {
		source: "stream",
		streamErrorCode,
	});

async function answerBidi(stream: WebTransportBidirectionalStream) {
	const reader = stream.readable.getReader();
	const writer = stream.writable.getWriter();
	for (let first = true; ; first = false) {
		const { done, value } = await reader.read();
		if (done) return writer.close();
		const [, word, code] = first
			? (/^(reset|stop) (\d+)/.exec(text(value)) ?? [])
			: [];
		if (word === "reset") return writer.abort(withCode(Number(code)));
		if (word === "stop") return reader.cancel(withCode(Number(code)));
		await writer.write(value);
	}
}

async function answerUni(
	session: ServerSession,
	stream: ReadableStream<Uint8Array>,
) {
	const parts: Uint8Array[] = [];
	for await (const part of stream) {
		parts.push(part);
		const [, code, reason] = /^close (\d+) (.*)$/.exec(text(part)) ?? [];
		if (code) return session.close({ code: Number(code), reason });
	}
	const back = await session.createUnidirectionalStream();
	back.end(Buffer.concat(parts));
}

/** Runs the C client against a Bun server. */
async function serve(
	peer: string[],
	work: string,
	env: Record<string, string>,
) {
	const ended: string[] = [];
	const failed: unknown[] = [];
	const over = Promise.withResolvers<void>();
	const note = (error: unknown) => {
		// What was open when a session closed fails with it.
		if (error instanceof WebTransportError && error.code === "E_SESSION_CLOSED")
			return;
		failed.push(error);
	};
	const each = async <T>(
		items: AsyncIterable<T>,
		answer: (item: T) => unknown,
	) => {
		for await (const item of items) Promise.resolve(answer(item)).catch(note);
	};
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls: {
			certPem: readFileSync(join(work, "one.pem"), "utf8"),
			keyPem: readFileSync(join(work, "one.key"), "utf8"),
		},
		onSession(session) {
			each(session.incomingDatagrams(), (one) =>
				session.sendDatagram(one),
			).catch(note);
			each(session.incomingBidirectionalStreams, answerBidi).catch(note);
			each(session.incomingUnidirectionalStreams, (one) =>
				answerUni(session, one),
			).catch(note);
			session.closed.then(({ code, reason }) => {
				ended.push(`${code} ${reason}`);
				if (ended.length === 2) over.resolve();
			}, note);
		},
	});
	try {
		const hash = readFileSync(join(work, "one.sha256")).toString("hex");
		const url = `https://127.0.0.1:${server.address.port}/`;
		const client = Bun.spawn([...peer, "connect", url, hash], {
			env: { ...process.env, ...env },
			stdio: ["ignore", "inherit", "inherit"],
			timeout: 2 * LIMIT_MS,
		});
		check((await client.exited) === 0, "the C client failed");
		await within(over.promise, "second close");
		check(ended[0] === "42 enough", `closed with ${ended[0]}`);
		check(ended[1] === "43 bye", `closed with ${ended[1]}`);
		check(failed.length === 0, `the Bun server failed: ${failed}`);
	} finally {
		await server.close();
	}
	console.log("ok C client, Bun server");
}

async function datagrams(transport: WebTransport) {
	const words = ["one", "", "three"];
	const writer = transport.datagrams.writable.getWriter();
	const reader = transport.datagrams.readable.getReader();
	for (const word of words) await writer.write(bytes(word));
	const back: string[] = [];
	while (back.length < words.length) {
		const { value } = await reader.read();
		back.push(text(value as Uint8Array));
	}
	check(back.sort().join() === words.sort().join(), `datagrams ${back}`);
}

async function streams(transport: WebTransport) {
	const sent = Uint8Array.from({ length: BULK }, (_, at) => (at * 31) % 251);
	const both = await transport.createBidirectionalStream();
	const writer = both.writable.getWriter();
	const [back] = await Promise.all([
		all(both.readable),
		writer.write(sent).then(() => writer.close()),
	]);
	check(Buffer.compare(back, sent) === 0, "the bulk came back changed");

	const out = (await transport.createUnidirectionalStream()).getWriter();
	await out.write(bytes("one way"));
	await out.close();
	const incoming = transport.incomingUnidirectionalStreams.getReader();
	const { value } = await incoming.read();
	check(value && text(await all(value)) === "one way", "one way and back");
}

async function refusals(transport: WebTransport) {
	const reset = await transport.createBidirectionalStream();
	await reset.writable.getWriter().write(bytes("reset 77"));
	const gone = await failure(reset.readable.getReader().read());
	check(gone.streamErrorCode === 77, `reset with ${gone.streamErrorCode}`);

	const stop = await transport.createBidirectionalStream();
	const writer = stop.writable.getWriter();
	await writer.write(bytes("stop 78"));
	// The package tells of a stop at the next write.
	const until = async () => {
		for (;;) await writer.write(bytes("more"));
	};
	const stopped = await failure(until());
	check(stopped.streamErrorCode === 78, `stop with ${stopped.streamErrorCode}`);
}

/** Runs a Bun client against the C server. */
async function connect(
	peer: string[],
	work: string,
	env: Record<string, string>,
) {
	const files = [join(work, "one.pem"), join(work, "one.key")];
	const server = Bun.spawn([...peer, "serve", ...files], {
		env: { ...process.env, ...env },
		stdio: ["ignore", "pipe", "inherit"],
		timeout: 4 * LIMIT_MS,
	});
	const lines = server.stdout.pipeThrough(new TextDecoderStream()).getReader();
	const { value: greeting = "" } = await within(lines.read(), "port");
	const [, port] = /^port (\d+)\n$/.exec(greeting) ?? [];
	const open = (path: string) =>
		new WebTransport(`https://127.0.0.1:${port}${path}`, {
			serverCertificateHashes: [
				{
					algorithm: "sha-256",
					value: readFileSync(join(work, "one.sha256")),
				},
			],
		});
	const first = open("/");
	await first.ready;
	await datagrams(first);
	await streams(first);
	await refusals(first);
	const out = (await first.createUnidirectionalStream()).getWriter();
	await out.write(bytes("close 42 enough"));
	const { closeCode, reason } = await first.closed;
	check(
		closeCode === 42 && reason === "enough",
		`closed ${closeCode} ${reason}`,
	);

	const second = open("/");
	await second.ready;
	second.close({ closeCode: 43, reason: "bye" });
	const { value: told = "" } = await within(lines.read(), "close");
	for (const path of ["/no", "/end"]) {
		const refused = open(path);
		refused.closed.catch(() => {});
		await failure(refused.ready);
	}
	let rest = told;
	for (;;) {
		const { done, value } = await lines.read();
		if (done) break;
		rest += value;
	}
	check((await server.exited) === 0, "the C server failed");
	check(rest === "closed 42 enough\nclosed 43 bye\n", `the C server: ${rest}`);
	console.log("ok Bun client, C server");
}

export async function interoperate(
	peer: string[],
	work: string,
	env: Record<string, string>,
): Promise<void> {
	await within(serve(peer, work, env), "end of the C client's run");
	await within(connect(peer, work, env), "end of the Bun client's run");
}
