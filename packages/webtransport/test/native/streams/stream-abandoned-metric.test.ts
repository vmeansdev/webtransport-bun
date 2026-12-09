import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import type { Writable } from "node:stream";
import {
	type ClientSession,
	createServer,
	type ServerSession,
} from "../../../src/index.js";
import {
	type GeneratedCert,
	generateCertForNames,
} from "../../helpers/certs.js";
import { readWithTimeout } from "../../helpers/harness.js";
import { connectWithRetry, openWTWithRetry } from "../../helpers/network.js";

// A stream the application drops without reading it to the end, stopping it
// or destroying it keeps its slot until the garbage collector finalises it.
// The server counts each such release in `streamsAbandoned` and warns once.

const WAIT_MS = 15_000;
const INSECURE = { tls: { insecureSkipVerify: true } } as const;

let cert: GeneratedCert | null;
beforeAll(() => {
	cert = generateCertForNames(["localhost", "127.0.0.1"]);
});
afterAll(() => cert?.cleanup());

async function settles(check: () => boolean, label: string): Promise<void> {
	const deadline = Date.now() + WAIT_MS;
	while (!check()) {
		if (Date.now() > deadline) throw new Error(`timed out: ${label}`);
		Bun.gc(true);
		await Bun.sleep(25);
	}
}

// In its own frame, so no local keeps the stream reachable afterwards.
async function openAndAbandon(session: ServerSession): Promise<void> {
	const stream = await session.createBidirectionalStream();
	stream.on("error", () => {});
	await new Promise<void>((resolve, reject) => {
		stream.write(new Uint8Array([1]), (err) => (err ? reject(err) : resolve()));
	});
}

// In its own frame, like openAndAbandon.
async function clientOpenAndAbandon(client: ClientSession): Promise<void> {
	const stream = await client.createBidirectionalStream();
	stream.on("error", () => {});
	await new Promise<void>((resolve, reject) => {
		stream.write(new Uint8Array([1]), (err) => (err ? reject(err) : resolve()));
	});
}

describe("streamsAbandoned", () => {
	it("counts a stream released by garbage collection and warns once", async () => {
		if (!cert) throw new Error("certificate generation failed");
		const warnings: string[] = [];
		let resolveSession!: (s: ServerSession) => void;
		const sessionP = new Promise<ServerSession>((res) => {
			resolveSession = res;
		});
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			log: (e) => {
				if (e.level === "warn") warnings.push(e.msg);
			},
			onSession: (session) => resolveSession(session),
		});
		const client = await openWTWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			INSECURE,
		);
		try {
			const session = await Promise.race([
				sessionP,
				Bun.sleep(WAIT_MS).then(() => {
					throw new Error("timed out: server session");
				}),
			]);
			expect(server.metricsSnapshot().streamsAbandoned).toBe(0);

			// The client ends its side of every stream it is offered.
			void (async () => {
				const reader = client.incomingBidirectionalStreams.getReader();
				for (;;) {
					const next = await readWithTimeout(
						reader,
						WAIT_MS,
						"incoming bidi stream",
					).catch(() => null);
					if (!next || next.done) return;
					void next.value.writable.close().catch(() => {});
				}
			})();

			// The documented release rule, with every stream kept referenced so
			// the garbage collector cannot be what releases it.
			const active = () => server.metricsSnapshot().streamsActive;
			const held: unknown[] = [];
			const write = (stream: Writable) =>
				new Promise<void>((resolve, reject) => {
					stream.write(new Uint8Array([1]), (err) =>
						err ? reject(err) : resolve(),
					);
				});

			const endedOnly = await session.createBidirectionalStream();
			held.push(endedOnly);
			endedOnly.on("error", () => {});
			endedOnly.end(new Uint8Array([1]));
			await Bun.sleep(500);
			expect(active()).toBe(1);
			endedOnly.resume();
			await settles(() => active() === 0, "read to the end releases");

			const destroyed = await session.createBidirectionalStream();
			held.push(destroyed);
			destroyed.on("error", () => {});
			await write(destroyed);
			destroyed.destroy();
			await settles(() => active() === 0, "destroy releases");

			const uni = await session.createUnidirectionalStream();
			held.push(uni);
			uni.end(new Uint8Array([1]));
			await settles(() => active() === 0, "ending an outgoing uni releases");
			expect(server.metricsSnapshot().streamsAbandoned).toBe(0);
			expect(held).toHaveLength(3);

			await openAndAbandon(session);
			await openAndAbandon(session);
			await settles(
				() => server.metricsSnapshot().streamsAbandoned === 2,
				"abandoned streams counted",
			);
			expect(server.metricsSnapshot().streamsActive).toBe(0);
			await settles(
				() => warnings.some((m) => m.includes("garbage collection")),
				"abandoned-stream warning",
			);
			expect(
				warnings.filter((m) => m.includes("garbage collection")),
			).toHaveLength(1);
			expect(session.metricsSnapshot().streamsAbandoned).toBe(2);
		} finally {
			client.close();
			await server.close();
		}
	}, 60_000);

	it("counts a client session's abandoned streams on that session", async () => {
		if (!cert) throw new Error("certificate generation failed");
		const server = createServer({
			port: 0,
			host: "127.0.0.1",
			tls: { certPem: cert.certPem, keyPem: cert.keyPem },
			onSession: () => {},
		});
		const client = await connectWithRetry(
			`https://127.0.0.1:${server.address.port}`,
			INSECURE,
		);
		try {
			expect(client.metricsSnapshot().streamsAbandoned).toBe(0);

			const kept = await client.createBidirectionalStream();
			kept.on("error", () => {});
			kept.destroy();
			await settles(
				() => client.metricsSnapshot().streamsActive === 0,
				"destroyed client stream released",
			);
			expect(client.metricsSnapshot().streamsAbandoned).toBe(0);

			await clientOpenAndAbandon(client);
			await settles(
				() => client.metricsSnapshot().streamsAbandoned === 1,
				"abandoned client stream counted",
			);
			expect(client.metricsSnapshot().streamsActive).toBe(0);
			// The server never abandoned anything.
			expect(server.metricsSnapshot().streamsAbandoned).toBe(0);
		} finally {
			client.close();
			await server.close();
		}
	}, 60_000);
});
