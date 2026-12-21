/**
 * `streamsIdle` on the native Node streams `connect()` hands out: a stream
 * whose `_read` is waiting on the transport (flowing, or a `read()` asked for)
 * is not idle, however long the peer stays quiet; one nobody reads is. The
 * W3C readables of both engines are pinned by
 * test/cross-engine/engine-parity-stream-idle.test.ts.
 */

import { afterAll, beforeAll, describe, expect, it } from "bun:test";
import type { Duplex } from "node:stream";
import {
	connect,
	createServer,
	type WebTransportServer,
} from "../../../src/index.js";
import { generateCertForNames } from "../../helpers/certs.js";
import { withTimeout } from "../../helpers/harness.js";

const WAIT_MS = 5000;
const THRESHOLD_MS = 100;
const PAST_MS = 180;

const cert = generateCertForNames(["localhost", "127.0.0.1"]);
if (!cert) throw new Error("openssl is required for the stream idle tests");

let server: WebTransportServer;

beforeAll(() => {
	server = createServer({
		port: 0,
		host: "127.0.0.1",
		tls: { certPem: cert.certPem, keyPem: cert.keyPem },
		onSession: () => {},
	});
});

afterAll(async () => {
	await withTimeout(server.close(), WAIT_MS, "server close");
	cert.cleanup();
});

const write = (stream: Duplex, byte: number) =>
	withTimeout(
		new Promise<void>((resolve, reject) =>
			stream.write(Uint8Array.of(byte), (err) =>
				err ? reject(err) : resolve(),
			),
		),
		WAIT_MS,
		"write",
	);

describe("native Node streams and streamsIdle", () => {
	it("counts a stream with a pending _read as not idle, and one nobody reads as idle", async () => {
		const session = await withTimeout(
			connect(`https://127.0.0.1:${server.address.port}/`, {
				tls: { insecureSkipVerify: true },
				limits: { streamIdleWarningMs: THRESHOLD_MS },
			}),
			WAIT_MS,
			"connect",
		);
		try {
			const idle = () => session.metricsSnapshot().streamsIdle;
			const active = () => session.metricsSnapshot().streamsActive;
			const flowing = await session.createBidirectionalStream();
			await write(flowing, 1);
			// A pending read alone cannot be idle, even after the threshold.
			flowing.on("data", () => {});
			await Bun.sleep(PAST_MS);
			expect(flowing.destroyed, "first flowing duplex stays open").toBe(false);
			expect(active()).toBe(1);
			expect(flowing.readableFlowing).toBe(true);
			expect(idle()).toBe(0);
			const unread = await session.createBidirectionalStream();
			await write(unread, 2);
			await Bun.sleep(PAST_MS);
			expect(active()).toBe(2);
			expect(unread.readableFlowing).not.toBe(true);
			expect(idle()).toBe(1);

			// Engage that exact stream and keep both reads parked long enough
			// to distinguish sustained demand from a one-time activity bump.
			unread.on("data", () => {});
			await Bun.sleep(PAST_MS);
			expect(active(), "both pending streams remain active").toBe(2);
			expect([flowing.readableFlowing, unread.readableFlowing]).toEqual([
				true,
				true,
			]);
			expect(idle()).toBe(0);
			flowing.destroy();
			unread.destroy();
		} finally {
			session.close();
		}
	}, 20_000);
});
