import { expect, test } from "bun:test";
import {
	type WebTransportDatagramHost,
	WebTransportSendGroup,
} from "../../src/native/facade/w3c-datagrams.js";
import {
	buildTransportConnectionStats,
	resolveTransportSendPolicy,
	wireDrainingSignals,
} from "../../src/native/facade/webtransport-facade-helpers.js";
import { bufferSourceToUint8 } from "../../src/native/options/validate-client.js";
import type {
	BufferSource,
	ClientSession,
} from "../../src/native/types/types-session.js";
import { withTimeout } from "../helpers/harness.js";

test("group ownership is by transport identity even for identical group numbers", () => {
	const a = {} as WebTransportDatagramHost;
	const b = {} as WebTransportDatagramHost;
	const group = WebTransportSendGroup._create(a, 7);
	const local = WebTransportSendGroup._create(b, 7);
	expect(
		resolveTransportSendPolicy(b, { sendGroup: local, sendOrder: -3 }),
	).toEqual({ groupId: 7, sendOrder: -3 });
	for (const sendGroup of [group, {} as WebTransportSendGroup]) {
		let failure: unknown;
		try {
			resolveTransportSendPolicy(b, { sendGroup });
		} catch (error) {
			failure = error;
		}
		expect(failure).toBeInstanceOf(DOMException);
		expect(failure).toMatchObject({ name: "InvalidStateError" });
	}
});

test("getStats rejects failed state and connection rejection even with fallback counters", async () => {
	const counters = {
		bytesSent: 22,
		bytesReceived: 17,
		datagramsOut: 3,
		datagramsIn: 4,
	};
	for (const state of ["failed", "connecting"] as const) {
		const session =
			state === "failed"
				? Promise.resolve({} as ClientSession)
				: Promise.reject(new Error("dial failed"));
		const request = buildTransportConnectionStats(state, session, counters);
		await expect(request, "failed stats must reject").rejects.toBeInstanceOf(
			DOMException,
		);
		await expect(request).rejects.toMatchObject({ name: "InvalidStateError" });
	}
});

test("draining observation settles when the session signal rejects before closed", async () => {
	const pending = new Promise<never>(() => {});
	const drain = Promise.withResolvers<void>();
	let observed = false;
	const signal = new Promise<void>((resolve) => {
		wireDrainingSignals(
			pending,
			Promise.resolve({
				draining: drain.promise,
			} as ClientSession),
			() => {
				observed = true;
				resolve();
			},
		);
	});
	await Promise.resolve();
	expect(observed, "hold until drain signal").toBe(false);
	drain.reject(new Error("session ended"));
	await expect(withTimeout(signal, 500, "draining")).resolves.toBeUndefined();
});

test("certificate bytes accept bounded views but reject array-like impostors", () => {
	const bytes = new Uint8Array([0, 31, 42, 255]);
	expect([...bufferSourceToUint8(new DataView(bytes.buffer, 1, 2))]).toEqual([
		31, 42,
	]);
	expect(() =>
		bufferSourceToUint8([31, 42] as unknown as BufferSource),
	).toThrow(expect.objectContaining({ code: "E_INVALID_ARGUMENT" }));
});
