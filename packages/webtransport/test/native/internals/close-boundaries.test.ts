import { expect, test } from "bun:test";
import {
	__TESTING__,
	createServer,
	WebTransportError,
} from "../../../src/index.js";
import { getNativeOrThrow } from "../../../src/native/addon.js";
import type { NativeSessionHandle } from "../../../src/native/addon-types.js";
import { NativeServerSession } from "../../../src/native/session/server-session.js";
import { raceDrainingWithClosed } from "../../../src/native/session/session-common.js";
import type { CloseInfo } from "../../../src/shared/types.js";
import { nextWithTimeout, withTimeout } from "../../helpers/harness.js";
import { nativeFailure } from "../../helpers/native-failure.js";

test("server maps a synchronous TLS snapshot exception and drains an admitted callback", async () => {
	const release = Promise.withResolvers<void>();
	const observed = Promise.withResolvers<CloseInfo>();
	const server = createServer({
		port: 0,
		tls: { certPem: "", keyPem: "" },
		onSession: async (session) => {
			observed.resolve(session.closed);
			await withTimeout(release.promise, 3000, "release callback");
		},
	});
	const proto = getNativeOrThrow().ServerHandle.prototype;
	const original = proto.tlsSnapshot;
	try {
		let error: unknown;
		try {
			proto.tlsSnapshot = () => {
				throw nativeFailure("E_TLS: snapshot failure");
			};
			server.tlsSnapshot();
		} catch (cause) {
			error = cause;
		} finally {
			proto.tlsSnapshot = original;
		}
		expect(error).toBeInstanceOf(WebTransportError);
		expect(error).toMatchObject({
			code: "E_TLS",
			message: "E_TLS: snapshot failure",
		});
		__TESTING__
			.serverInternals(server)
			.deliverSessionEventsForTests([
				{ name: "session", id: "held", peerIp: "127.0.0.1", peerPort: 40000 },
			]);
		let settled = false;
		const closing = server.close().then(() => {
			settled = true;
		});
		expect(
			await withTimeout(observed.promise, 1000, "owned session closed"),
		).toEqual({ code: 3993, reason: "E_SERVER_CLOSING" });
		await Bun.sleep(0);
		expect(settled).toBe(false);
		release.resolve();
		await withTimeout(closing, 1000, "drained callback");
	} finally {
		release.resolve();
		await withTimeout(server.close(), 3000, "server cleanup");
	}
});

test("rejected session closure still fulfills draining before a parked native wait", async () => {
	const wait = Promise.withResolvers<void>();
	const closed = Promise.withResolvers<CloseInfo>();
	try {
		const drain = raceDrainingWithClosed(
			{ waitDraining: () => wait.promise } as NativeSessionHandle,
			closed.promise,
		);
		const beforeClose = await Promise.race([
			drain.then(
				() => "fulfilled",
				() => "rejected",
			),
			Bun.sleep(0).then(() => "pending"),
		]);
		expect(beforeClose, "draining must wait until a drain or a close").toBe(
			"pending",
		);
		closed.reject(new Error("handshake refused"));
		expect(
			await withTimeout(drain, 1000, "drain after failure"),
		).toBeUndefined();
	} finally {
		wait.resolve();
	}
});

test("a server datagram read failure preserves the native code instead of signaling EOF", async () => {
	const closed = Promise.withResolvers<CloseInfo>();
	const fail = async () => {
		throw nativeFailure("E_INTERNAL: allocation failed");
	};
	const session = new NativeServerSession(
		{
			readDatagram: fail,
			readDatagramBatch: fail,
		} as unknown as NativeSessionHandle,
		closed.promise,
		100,
	);
	try {
		const iterator = session.incomingDatagrams()[Symbol.asyncIterator]();
		const failure = nextWithTimeout(iterator, 1000, "server read failure");
		await expect(
			failure,
			"native read failure must reject with WebTransportError",
		).rejects.toBeInstanceOf(WebTransportError);
		await expect(failure).rejects.toMatchObject({
			name: "WebTransportError",
			code: "E_INTERNAL",
			message: "E_INTERNAL: allocation failed",
		});
	} finally {
		closed.resolve({ code: 0, reason: "" });
	}
});

test("the immediate exit hook flushes pending closes once with a 250 ms budget", async () => {
	const { runChild } = await import("../../helpers/child.js");
	const { exitCode, stderr, result } = await runChild(
		`
 const {__TESTING__} = await import(PUBLIC_MODULE);
 const {join,dirname} = await import("node:path");
 const {flushClientClosesOnExit} = await import(join(dirname(PUBLIC_MODULE),"native/session/session-common.ts"));
 const calls = [];
 __TESTING__.nativeAddonForTests.flushClientCloses = ms => {calls.push(ms);return 0;};
 flushClientClosesOnExit();
 flushClientClosesOnExit();
 const beforeExit = calls.slice();
 process.on("exit",()=>report({beforeExit, calls}));
 process.exit(0);
 `,
		{},
		3000,
	);
	expect(exitCode, stderr).toBe(0);
	expect(result, "flush once at exit and never during registration").toEqual({
		beforeExit: [],
		calls: [250],
	});
});
