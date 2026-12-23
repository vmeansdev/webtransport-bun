import { expect, test } from "bun:test";
import { WasmSession } from "../../src/wasm/api.js";
import {
	bindSessionLog,
	WasmClientLog,
} from "../../src/wasm/client/client-log.js";
import { buildManagerSessionEvents } from "../../src/wasm/manager/manager-events.js";
import { sessionKey } from "../../src/wasm/manager/reservations.js";
import { fakeManager } from "../helpers/wasm-limits-setup.js";

test("retry after close reports the requested stream direction", () => {
	const { manager } = fakeManager();
	const s = new WasmSession(manager, 7, 11n, 4);
	s._markEstablished();
	s._markClosed({ code: 0, reason: "" });
	for (const [bidi, kind] of [
		[true, "bidirectional"],
		[false, "unidirectional"],
	] as const) {
		expect(() => s._retryStreamOpen(bidi)).toThrow(
			`E_SESSION_CLOSED: cannot create a ${kind} stream after session close`,
		);
	}
});
test("session end warning is only for peer-initiated termination", () => {
	for (const local of [false, true]) {
		const seen: string[] = [];
		const s = {
			isClosingOrClosed: local,
			_markClosed() {},
		} as unknown as WasmSession;
		bindSessionLog(
			s,
			new WasmClientLog((e) => seen.push(e.msg), true, "localhost"),
		);
		const sessions = new Map([[sessionKey(7, 11n), s]]);
		const events = buildManagerSessionEvents({
			sessionBook: { sessions },
			emitLog() {},
			reservations: { _releaseSessionHostReservations() {} },
			streamRegistry: { owners: new Map() },
		} as never);
		events.onSessionClosed?.(7, 11n, 3990, "E_SESSION_IDLE_TIMEOUT", "");
		expect(sessions.size).toBe(0);
		expect(seen).toEqual(
			local ? [] : ["session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)"],
		);
	}
});
