import { describe, expect, it } from "bun:test";
import {
	connect,
	createServer,
	type ServerSession,
	WebTransportError,
} from "../../../src/index.js";
import { __TESTING__ } from "../../../src/internal.js";
import { waitFor, withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

describe("internal waitUntilAvailable native signaling", () => {
	it("NativeServerSession.createBidirectionalStream uses native waitBidiCapacity when available", async () => {
		let openAttempts = 0;
		const waits: number[] = [];
		const session = __TESTING__.createNativeServerSessionForTests({
			createBidiStream: async () => {
				openAttempts++;
				if (openAttempts === 1) {
					throw nativeFailure("E_LIMIT_EXCEEDED");
				}
				return {
					id: 42,
					read: async () => null,
					write: async () => {},
					closeWrite: async () => {},
					stopSending: async () => {},
					reset: async () => {},
				};
			},
			waitBidiCapacity: async (remainingMs: number) => {
				waits.push(remainingMs);
			},
			close: () => {},
		});

		const stream = await session.createBidirectionalStream({
			waitUntilAvailable: true,
		});
		expect(stream).toBeDefined();
		expect(openAttempts).toBe(2);
		expect(waits.length).toBe(1);
		expect(waits[0]).toBeGreaterThan(0);
	});

	it("NativeServerSession.createUnidirectionalStream uses native waitUniCapacity when available", async () => {
		let openAttempts = 0;
		const waits: number[] = [];
		const session = __TESTING__.createNativeServerSessionForTests({
			createUniStream: async () => {
				openAttempts++;
				if (openAttempts === 1) {
					throw nativeFailure("E_LIMIT_EXCEEDED");
				}
				return {
					id: 7,
					write: async () => {},
					close: async () => {},
					reset: async () => {},
				};
			},
			waitUniCapacity: async (remainingMs: number) => {
				waits.push(remainingMs);
			},
			close: () => {},
		});

		const stream = await session.createUnidirectionalStream({
			waitUntilAvailable: true,
		});
		expect(stream).toBeDefined();
		expect(openAttempts).toBe(2);
		expect(waits.length).toBe(1);
		expect(waits[0]).toBeGreaterThan(0);
	});

	it("NativeClientSession.createBidirectionalStream uses native waitBidiCapacity when available", async () => {
		let openAttempts = 0;
		const waits: number[] = [];
		const session = __TESTING__.createNativeClientSessionForTests({
			createBidiStream: async () => {
				openAttempts++;
				if (openAttempts === 1) {
					throw nativeFailure("E_LIMIT_EXCEEDED");
				}
				return {
					id: 42,
					read: async () => null,
					write: async () => {},
					closeWrite: async () => {},
					stopSending: async () => {},
					reset: async () => {},
				};
			},
			waitBidiCapacity: async (remainingMs: number) => {
				waits.push(remainingMs);
			},
			close: () => {},
		});

		const stream = await session.createBidirectionalStream({
			waitUntilAvailable: true,
		});
		expect(stream).toBeDefined();
		expect(openAttempts).toBe(2);
		expect(waits.length).toBe(1);
		expect(waits[0]).toBeGreaterThan(0);
	});

	it("NativeClientSession.createUnidirectionalStream uses native waitUniCapacity when available", async () => {
		let openAttempts = 0;
		const waits: number[] = [];
		const session = __TESTING__.createNativeClientSessionForTests({
			createUniStream: async () => {
				openAttempts++;
				if (openAttempts === 1) {
					throw nativeFailure("E_LIMIT_EXCEEDED");
				}
				return {
					id: 7,
					write: async () => {},
					close: async () => {},
					reset: async () => {},
				};
			},
			waitUniCapacity: async (remainingMs: number) => {
				waits.push(remainingMs);
			},
			close: () => {},
		});

		const stream = await session.createUnidirectionalStream({
			waitUntilAvailable: true,
		});
		expect(stream).toBeDefined();
		expect(openAttempts).toBe(2);
		expect(waits.length).toBe(1);
		expect(waits[0]).toBeGreaterThan(0);
	});
});

for (const kind of ["bidi", "uni"] as const) {
	it(`native server ${kind} contention counts each waiting open once`, async () => {
		let accepted!: (session: ServerSession) => void;
		const peer = new Promise<ServerSession>((resolve) => {
			accepted = resolve;
		});
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			limits: {
				maxStreamsPerSessionUni: 1,
				maxStreamsPerSessionBidi: 1,
				backpressureTimeoutMs: 1000,
			},
			onSession: (session) => accepted(session),
		});
		let client: Awaited<ReturnType<typeof connect>> | undefined;
		try {
			client = await withTimeout(
				connect(`https://127.0.0.1:${server.address.port}`, {
					tls: { insecureSkipVerify: true },
				}),
				4000,
				"connect",
			);
			const session = await withTimeout(peer, 4000, "server acceptance");
			const open = (waitUntilAvailable: boolean) =>
				kind === "bidi"
					? session.createBidirectionalStream({ waitUntilAvailable })
					: session.createUnidirectionalStream({ waitUntilAvailable });
			const holder = await withTimeout(open(false), 2000, "initial stream");
			holder.on("error", () => {});
			const refusals = () => server.metricsSnapshot().limitExceededCount;
			const before = refusals();
			// The retry marker never comes from public caller options.
			const forged = { waitUntilAvailable: true, alreadyRefused: true };
			const invalid =
				kind === "bidi"
					? session.createBidirectionalStream(forged)
					: session.createUnidirectionalStream(forged);
			await expect(
				withTimeout(invalid, 1500, "forged marker"),
			).rejects.toMatchObject({ code: "E_INVALID_ARGUMENT" });
			expect(refusals()).toBe(before);
			const n = 4;
			const settled = Promise.allSettled(
				Array.from({ length: n }, () =>
					open(true).then((stream) => {
						stream.on("error", () => {});
						return stream;
					}),
				),
			);
			await waitFor(
				refusals,
				(count) => count >= before + n,
				750,
				2,
				"all initial refusals",
			);
			expect(refusals() - before).toBe(n);
			holder.destroy();
			const outcomes = await withTimeout(settled, 2500, "one released slot");
			const winners = outcomes.filter(
				(result) => result.status === "fulfilled",
			);
			try {
				expect(winners).toHaveLength(1);
				for (const result of outcomes)
					if (result.status === "rejected") {
						expect(result.reason).toBeInstanceOf(WebTransportError);
						expect(result.reason).toMatchObject({
							code: "E_BACKPRESSURE_TIMEOUT",
						});
					}
				expect(session.metricsSnapshot().streamsActive).toBe(1);
				expect(refusals() - before, "one refusal per waiting server open").toBe(
					n,
				);
				await expect(
					withTimeout(open(false), 1500, "new refusal"),
				).rejects.toMatchObject({ code: "E_LIMIT_EXCEEDED" });
				expect(refusals() - before).toBe(n + 1);
			} finally {
				for (const result of winners) result.value.destroy();
			}
		} finally {
			client?.close();
			await withTimeout(server.close(), 4000, "server cleanup");
		}
	}, 18000);
}
