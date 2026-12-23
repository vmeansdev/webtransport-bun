import { expect, test } from "bun:test";
import { sendDatagramMirrorChecked } from "../../src/native/datagrams/datagram-mirror-core.js";
import {
	decodeMirrorAdmission,
	decodeMirrorReports,
	sendDatagramMirrorPacedChecked,
} from "../../src/native/datagrams/datagram-mirror-paced.js";
import { quicLbOptionsError } from "../../src/native/options/quic-lb.js";
import {
	readGroupConfig,
	type readGroupStateSnapshot,
} from "../../src/native/recv/read-group.js";
import {
	serverInternals,
	sessionWebStreams,
} from "../../src/native/server/server-internals.js";
import { NativeServerSession } from "../../src/native/session/server-session.js";
import {
	finishNativeSendHandle,
	teardownNativeBidiHandle,
} from "../../src/native/streams/stream-common.js";
import { ServerBidiResource } from "../../src/native/streams/web-streams-server-resource.js";
import { ServerIncomingUniResource } from "../../src/native/streams/web-streams-server-uni.js";
import { WebTransportError } from "../../src/shared/errors.js";
import { normalizeRingBytes } from "../../src/sink/sink.js";
import { SinkReader } from "../../src/sink-reader.js";
import { deliverQueued } from "../../src/wasm/manager/reservations.js";
import { withTimeout } from "../helpers/harness.js";

test("session routes each probe to the right handle and stops forwarding after close", async () => {
	const calls: string[] = [];
	let resolve!: (info: { code: number; reason: string }) => void;
	const closed = new Promise<{ code: number; reason: string }>((r) => {
		resolve = r;
	});
	let bidi = true;
	let uni = 2;
	const discard = (name: string, count: number) => async (ms: number) => {
		calls.push(name + ":" + ms);
		return count;
	};
	const handle = {
		discardDatagram: async (ms?: number) => {
			calls.push("one");
			return ms === 31;
		},
		discardDatagrams: discard("many", 2),
		discardBidiStreams: discard("bidi", 3),
		discardUniStreams: discard("uni", 4),
		handleBidiProbe: async () => {
			calls.push("probe bidi");
			return bidi;
		},
		handleUniProbe: async () => {
			calls.push("probe uni");
			return uni;
		},
		enableBidiDiscard() {
			calls.push("enable bidi");
		},
		enableUniDiscard() {
			calls.push("enable uni");
		},
		close() {
			throw Error("close failed");
		},
	};
	const s = new NativeServerSession(handle as never, closed, 100);
	expect(() => s.close({ code: 9 })).toThrow("close failed");
	expect(await s.discardIncomingDatagram(31)).toBe(true);
	expect(
		await s.discardIncomingDatagrams(32),
		"actual discarded datagram count",
	).toBe(2);
	expect(
		await s.discardIncomingBidiStreams(33),
		"actual discarded bidi count",
	).toBe(3);
	expect(
		await s.discardIncomingUniStreams(34),
		"actual discarded uni count",
	).toBe(4);
	expect(await s.__handleIncomingBidiProbe()).toBe(true);
	expect(await s.__handleIncomingUniProbe(), "uni echo handled").toBe(2);
	bidi = false;
	uni = 1;
	expect(await s.__handleIncomingBidiProbe(), "live bidi miss").toBe(false);
	expect(await s.__handleIncomingUniProbe()).toBe(1);
	uni = 0;
	expect(await s.__handleIncomingUniProbe()).toBe(0);
	expect(await s.discardIncomingDatagram(32)).toBe(false);
	s.__enableIncomingBidiDiscard();
	s.__enableIncomingUniDiscard();
	expect(calls).toEqual([
		"one",
		"many:32",
		"bidi:33",
		"uni:34",
		"probe bidi",
		"probe uni",
		"probe bidi",
		"probe uni",
		"probe uni",
		"one",
		"enable bidi",
		"enable uni",
	]);
	resolve({ code: 42, reason: "peer" });
	expect(await withTimeout(s.closed, 500, "peer close")).toEqual({
		code: 42,
		reason: "peer",
	});
	expect(await s.discardIncomingDatagram(33)).toBeNull();
	expect(await s.__handleIncomingBidiProbe()).toBe(false);
	expect(await s.__handleIncomingUniProbe()).toBe(0);
	expect(await s.discardIncomingDatagrams(32)).toBeNull();
	expect(await s.discardIncomingBidiStreams(33)).toBeNull();
	expect(await s.discardIncomingUniStreams(34)).toBeNull();
	expect(calls).toHaveLength(12);
});

for (const end of ["dispose", "reset", "stopSending"] as const)
	test(`incoming uni ${end} releases once even if stop and disposal throw`, () => {
		const events: (string | number)[] = [];
		const resource = new ServerIncomingUniResource(
			{
				stopSending(code: number) {
					events.push(code);
					throw Error("gone");
				},
				dispose() {
					events.push("dispose");
					throw Error("gone");
				},
			} as never,
			() => events.push("released"),
		);
		if (end === "dispose") resource.dispose();
		else {
			expect(() => resource[end](-1)).toThrow(
				expect.objectContaining({ code: "E_INVALID_ARGUMENT" }),
			);
			resource[end](37);
		}
		resource.dispose();
		const stops = end === "stopSending" ? [37, 0] : [end === "reset" ? 37 : 0];
		expect(events).toEqual([...stops, "dispose", "released"]);
		expect(resource.handle).toBeNull();
		expect(resource.readOwner.releasedError).toBeFunction();
		expect(resource.readOwner.releasedError?.()).toBeUndefined();
	});

test("finish and abort preserve failure identity and release after a failed stop", () => {
	const failure = Error("finish failed");
	const events: unknown[] = [];
	const done = () => events.push("finished");
	const fail = (e: unknown) => events.push(e);
	finishNativeSendHandle({}, done, fail);
	finishNativeSendHandle(
		{
			finish() {
				throw failure;
			},
		},
		done,
		fail,
	);
	teardownNativeBidiHandle(
		{
			stopSending(code: number) {
				events.push("stop:" + code);
				throw Error("gone");
			},
			reset(code: number) {
				events.push(code);
			},
			dispose() {
				events.push("dispose");
				throw Error("gone");
			},
		},
		true,
		null,
	);
	expect(events, "failed stop attempted before reset").toEqual([
		"finished",
		failure,
		"stop:0",
		0,
		"dispose",
	]);
	expect(events[1]).toBe(failure);
});

test("queued delivery hands off ownership up to the throwing callback and releases the rest", () => {
	const error = Error("stop");
	for (let failAt = 0; failAt < 4; failAt++) {
		const released: number[] = [],
			seen: number[] = [];
		const items = [0, 1, 2, 3].map((i) => ({
			data: Uint8Array.of(i),
			reservation: {
				bytes: 1,
				released: false,
				release() {
					released.push(i);
					return true;
				},
			},
		}));
		let caught: unknown;
		try {
			deliverQueued(items, (item) => {
				const i = item.data[0] as number;
				seen.push(i);
				if (i === failAt) throw error;
			});
		} catch (e) {
			caught = e;
		}
		expect(caught).toBe(error);
		expect(seen).toEqual([0, 1, 2, 3].slice(0, failAt + 1));
		expect(released).toEqual([0, 1, 2, 3].slice(failAt + 1));
	}
});

test("unsupported registry objects and inconsistent sink descriptors fail immediately", () => {
	expect(() => serverInternals({})).toThrow(TypeError);
	expect(() => sessionWebStreams({})).toThrow(TypeError);
	const sab = new SharedArrayBuffer(192 + 2048),
		dv = new DataView(sab);
	const open = () =>
		new SinkReader(
			{
				version: 1,
				dataCapacity: 1024,
				flags: 0,
				clock: "monotonic",
				monotonicAnchorUs: 0,
				wallAnchorUs: 0,
				framing: null,
			},
			sab,
		);
	expect(open).toThrow(/E_SINK_BAD_BUFFER/);
	dv.setUint32(4, 1, true);
	dv.setUint32(8, 1024, true);
	dv.setUint32(16, 192, true);
	expect(open, "bad sink magic alone").toThrow(/E_SINK_BAD_BUFFER/);
	dv.setUint32(0, 0x5754534b, true);
	dv.setUint32(8, 2048, true);
	expect(open).toThrow(/E_SINK_BAD_BUFFER: .*capacity/);
	dv.setUint32(8, 1024, true);
	expect(open).not.toThrow();
	dv.setUint32(4, 2, true);
	expect(open).toThrow(/E_SINK_BAD_BUFFER/);
});

test("a fresh read group has no live work", () => {
	expect(Object.isFrozen(readGroupConfig())).toBe(true);
	const isolated =
		require("../../src/native/recv/read-group.ts?empty-group") as {
			readGroupStateSnapshot: typeof readGroupStateSnapshot;
		};
	expect(isolated.readGroupStateSnapshot()).toEqual({
		attached: 0,
		feeding: 0,
		heldBytes: 0,
		nativeQueued: 0,
		nativeQueuedBytes: 0,
		nativeLiveKeys: 0,
		directFallbacks: 0,
	});
});

test("mirror admission and reports separate scheduling from delivery", () => {
	expect(
		decodeMirrorAdmission(["a"], {
			admitted: 1,
			paced: true,
			refused: new Uint32Array(),
			codes: new Uint8Array(),
		}),
	).toEqual({ admitted: 1, refused: [] });
	expect(
		decodeMirrorReports([
			{ target: "a", code: 1 },
			{ target: "b", code: 2 },
			{ target: "c", code: 99 },
		]).map((r) => [r.target, r.error.code]),
	).toEqual([
		["a", "E_SESSION_CLOSED"],
		["b", "E_QUEUE_FULL"],
		["c", "E_INTERNAL"],
	]);
	expect(() =>
		sendDatagramMirrorPacedChecked(
			() => {
				throw Error("must not send");
			},
			null as never,
			Uint8Array.of(1),
		),
	).toThrow(TypeError);
	for (const value of [-1, 1.5]) {
		expect(quicLbOptionsError({ serverId: [1], nonceLen: value })).toContain(
			"nonceLen",
		);
		expect(
			quicLbOptionsError({ serverId: [1], nonceLen: 8, configRotation: value }),
		).toContain("configRotation");
	}
});

import { ReadGroupPump } from "../../src/native/recv/read-group-pump.js";
import {
	bindServerInternals,
	sendServerMirrorPaced,
} from "../../src/native/server/server-internals-binding.js";
import { nativeFailure } from "../helpers/native-failure.js";

test("group diagnostics distinguish native backlog, active feeders and held bytes", () => {
	const group = {
		queued: 3,
		queuedBytes: 42,
		liveKeys: 2,
		batchedEntries: 11,
		dataEntries: 17,
	};
	const pump = new ReadGroupPump(group as never);
	expect(pump.nativeQueue()).toEqual({
		queued: 3,
		queuedBytes: 42,
		liveKeys: 2,
	});
	expect(pump.nativeBatchedEntries()).toBe(11);
	expect(pump.nativeDataEntries()).toBe(17);
	expect(pump.feeding).toBe(0);
	expect(pump.heldBytes()).toBe(0);
	group.queuedBytes = 17;
	expect(pump.nativeQueue().queuedBytes).toBe(17);
	const legacy = new ReadGroupPump({} as never);
	expect(legacy.nativeQueue()).toEqual({
		queued: 0,
		queuedBytes: 0,
		liveKeys: 0,
	});
	expect(legacy.nativeBatchedEntries()).toBe(0);
	expect(legacy.nativeDataEntries()).toBe(0);
});

test("paced admission refuses unavailable or inactive native pacers", () => {
	const diagnostics: string[] = [];
	for (const handle of [
		{},
		{ sendDatagramMirrorPaced: () => ({ paced: false }) },
	]) {
		let failure: unknown;
		try {
			sendServerMirrorPaced(handle as never, ["a"], Uint8Array.of(7));
		} catch (e) {
			failure = e;
		}
		expect(failure).toBeInstanceOf(WebTransportError);
		expect((failure as WebTransportError).code).toBe("E_UNSUPPORTED_ARGUMENT");
		expect((failure as WebTransportError).message).toContain(
			"E_UNSUPPORTED_ARGUMENT",
		);
		diagnostics.push((failure as WebTransportError).message);
	}
	expect(diagnostics[1], "different pacer diagnostics").not.toBe(
		diagnostics[0],
	);
	const sent: unknown[] = [];
	const handle = {
		sendDatagramMirrorPaced(ids: string[], bytes: Uint8Array) {
			sent.push(ids, Array.from(bytes));
			return {
				admitted: 1,
				paced: true,
				refused: new Uint32Array(),
				codes: new Uint8Array(),
			};
		},
	};
	expect(
		sendServerMirrorPaced(handle as never, ["a"], Uint8Array.of(7)),
	).toEqual({ admitted: 1, refused: [] });
	expect(sent).toEqual([["a"], [7]]);
});
test("server binding exposes only available diagnostics and reports an unavailable reflector", () => {
	const bare = {};
	bindServerInternals(
		bare as never,
		{} as never,
		() => {},
		() => 0,
	);
	expect(serverInternals(bare).__sendPathDiagnostics).toBeUndefined();
	expect(() => serverInternals(bare).setDatagramReflector(null)).toThrow(
		/E_UNSUPPORTED_ARGUMENT/,
	);
	const full = {};
	bindServerInternals(
		full as never,
		{ __sendPathDiagnostics: (phase: string) => `${phase} snapshot` } as never,
		() => {},
		() => 2,
	);
	expect(serverInternals(full).__sendPathDiagnostics?.("end")).toBe(
		"end snapshot",
	);
	expect(serverInternals(full).ownedSessionCountForTests()).toBe(2);
});

function failingTeardown(events: string[]) {
	const fail = (event: string): never => {
		events.push(event);
		throw Error("transport closed");
	};
	return new ServerBidiResource(
		{
			id: 77,
			read: async () => null,
			write: async () => nativeFailure("E_STREAM_RESET"),
			finish: async () => null,
			stopSending: (code) => fail("stop:" + code),
			reset: (code) => fail("reset:" + code),
			dispose: () => fail("dispose"),
		},
		() => events.push("released"),
	);
}

test("failed bidi teardown steps do not suppress later steps or release twice", () => {
	const events: string[] = [];
	const resource = failingTeardown(events);
	resource.stopSending(3);
	resource.dispose();
	resource.dispose();
	expect(events).toEqual([
		"stop:3",
		"stop:0",
		"reset:0",
		"dispose",
		"released",
	]);
	expect(resource.readOwner.current()).toBeNull();
});

test("disposing during a pending drain waits for the connection before touching the wire", async () => {
	const events: string[] = [];
	const resource = failingTeardown(events);
	let finish!: () => void;
	const closed = new Promise<void>((resolve) => {
		finish = resolve;
	});
	resource.readOwner.released = () => true;
	resource.endWithSession(closed);
	expect(resource.readOwner.current()).toMatchObject({ id: 77 });
	resource.dispose();
	expect(events).toEqual(["released"]);
	expect(resource.readOwner.current()).toBeNull();
	finish();
	await closed;
	resource.dispose();
	expect(events).toEqual(["released", "stop:0", "reset:0", "dispose"]);
});

test("a failed native reset does not obscure write failure or close the readable sibling", async () => {
	for (const op of ["write", "abort"]) {
		const events: string[] = [];
		const resource = failingTeardown(events);
		if (op === "write")
			await expect(resource.write(Uint8Array.of(1))).rejects.toMatchObject({
				code: "E_STREAM_RESET",
			});
		else resource.abort(undefined);
		expect(events).toEqual(["reset:0"]);
		expect(resource.readOwner.current()).toMatchObject({ id: 77 });
		resource.readOwner.onEnd();
		expect(events).toEqual(["reset:0", "dispose", "released"]);
	}
});

test("mirror rejects non-array targets before dispatch", () => {
	let dispatched = false;
	expect(() =>
		sendDatagramMirrorChecked(
			() => {
				dispatched = true;
				throw new Error("unexpected dispatch");
			},
			"peer" as never,
			Uint8Array.of(1),
		),
	).toThrow(TypeError);
	expect(dispatched).toBe(false);
});

test("ring normalization rejects nonpositive and nonfinite sizes before clamping", () => {
	for (const size of [0, -1, Number.NaN, Infinity, -Infinity]) {
		expect(() => normalizeRingBytes(size)).toThrow(/E_SINK_BAD_OPTIONS/);
	}
});
