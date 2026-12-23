import { expect, test } from "bun:test";
import {
	bindSessionLog,
	WasmClientLog,
} from "../../src/wasm/client/client-log.js";
import { WasmSessionIdle } from "../../src/wasm/session/session-idle.js";

function fixture(threshold = 30) {
	const log: unknown[] = [];
	let kind = false;
	let active = 0,
		idle = 2,
		touches = 0;
	const session = {
		conn: 7,
		sessionId: 11n,
		isClosingOrClosed: false,
		peer: { ip: "192.0.2.1", port: 99 },
	};
	const mgr = {
		isServer: true,
		options: {
			limits: {
				streamIdleWarningMs: threshold,
				maxStreamsPerSessionBidi: 2,
				maxStreamsPerSessionUni: 4,
			},
		},
		streamRegistry: {
			activeCount: (conn: number, id: bigint, bidi: boolean) => {
				expect([conn, id, bidi]).toEqual([7, 11n, kind]);
				return active;
			},
			idleCount: (conn: number, id: bigint, ms: number) => {
				expect([conn, id, ms]).toEqual([7, 11n, 30]);
				return idle;
			},
		},
		emitLog: (...args: unknown[]) => log.push(args),
		openStream: () => {
			throw refusal;
		},
	};
	let refusal: unknown;
	const owner = session as unknown as ConstructorParameters<
		typeof WasmSessionIdle
	>[1];
	const warning = new WasmSessionIdle(
		mgr as unknown as ConstructorParameters<typeof WasmSessionIdle>[0],
		owner,
	);
	function give(bidi: boolean, count: number) {
		kind = bidi;
		active = count;
		warning.handOut({
			bidi,
			_activity: {
				touch() {
					touches++;
				},
			},
		} as Parameters<WasmSessionIdle["handOut"]>[0]);
	}
	return {
		give,
		warning,
		log,
		owner,
		session,
		mgr,
		touches: () => touches,
		setIdle: (n: number) => {
			idle = n;
		},
		refuse: (e: unknown) => {
			refusal = e;
			return warning.open(false, false);
		},
	};
}
const message =
	"stream limit reached with 2 idle streams (no application activity for 30 ms or more): a stream dropped without close() or cancel() keeps its slot until the stream ends or the session closes (or, for some native streams, until garbage collection)";
test("WASM warning uses the handed-out stream kind and fires only once at its cap", () => {
	for (const bidi of [false, true]) {
		const f = fixture();
		const cap = bidi ? 2 : 4;
		f.give(bidi, cap - 1);
		expect(f.log).toEqual([]);
		f.setIdle(0);
		f.give(bidi, cap);
		expect(f.log).toEqual([]);
		f.setIdle(2);
		f.give(bidi, cap);
		f.give(bidi, cap);
		expect(f.log).toEqual([
			[
				"streams_idle",
				{ level: "warn", msg: message },
				{ sessionId: "11", peerIp: "192.0.2.1", peerPort: 99 },
			],
		]);
		expect(f.touches()).toBe(4);
	}
});
test("disabled or closing sessions have no idle streams and issue no warning", () => {
	for (const disabled of [true, false]) {
		const f = fixture(disabled ? 0 : 30);
		f.session.isClosingOrClosed = !disabled;
		expect(f.warning.count()).toBe(0);
		f.give(false, 4);
		expect(f.log).toEqual([]);
	}
});
test("only a stream refusal warns the client and the original rejection survives", () => {
	const f = fixture();
	f.mgr.isServer = false;
	bindSessionLog(
		f.owner,
		new WasmClientLog((e) => f.log.push(e), false, "private"),
	);
	for (const code of ["E_SESSION_CLOSED", "E_LIMIT_EXCEEDED"]) {
		const error = Object.assign(new Error("refused"), { code });
		let caught: unknown;
		try {
			f.refuse(error);
		} catch (e) {
			caught = e;
		}
		expect(caught).toBe(error);
		expect(f.log).toEqual(
			code === "E_SESSION_CLOSED" ? [] : [{ level: "warn", msg: message }],
		);
	}
});
