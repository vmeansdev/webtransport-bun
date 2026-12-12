/**
 * The manager's session event handlers on the paths a healthy engine never
 * takes: a payload with no host reservation, a reservation the budget
 * refuses, an event for a session or stream that is already gone, and a
 * stream whose close throws. Each must fail closed and leave no reservation
 * or map entry behind.
 */
import { describe, expect, test } from "bun:test";
import {
	buildManagerSessionEvents,
	type ManagerEventsHost,
} from "../../../src/wasm/manager/manager-events.js";
import { sessionKey } from "../../../src/wasm/manager/reservations.js";

type Loose = Record<string, unknown>;

function fakeHost(adopt: () => unknown = () => undefined) {
	const seen = {
		resourceErrors: [] as string[],
		callbackErrors: [] as unknown[],
		droppedByManager: 0,
		releasedConnections: [] as number[],
		releasedSessions: [] as string[],
	};
	const host = {
		isServer: false,
		isClosed: false,
		sessionBook: {
			sessions: new Map<string, Loose>(),
			liveClientConns: new Set<number>(),
		},
		streamRegistry: {
			streams: new Map<number, Loose>(),
			owners: new Map<number, { conn: number; sessionId: bigint }>(),
		},
		onSession: null,
		onCallbackError: (err: unknown) => seen.callbackErrors.push(err),
		releaseWhenIdle: false,
		reservations: {
			_adoptHostReservation: adopt,
			_releaseConnectionHostReservations: (conn: number) =>
				seen.releasedConnections.push(conn),
			_releaseSessionHostReservations: (conn: number, sessionId: bigint) =>
				seen.releasedSessions.push(sessionKey(conn, sessionId)),
		},
		close: async () => {},
		emitLog: () => {},
		_recordDatagramDropped: () => {
			seen.droppedByManager++;
		},
		_reportResourceError: (error: unknown) =>
			seen.resourceErrors.push(String((error as Error).message)),
	};
	const events = buildManagerSessionEvents(
		host as unknown as ManagerEventsHost,
	) as unknown as Record<string, (...args: unknown[]) => void>;
	return { host, events, seen };
}

const bytes = new Uint8Array([1, 2, 3]);

describe("wasm manager events on defensive paths", () => {
	test("a datagram without a host reservation is reported and dropped", () => {
		const { events, seen } = fakeHost();
		events.onDatagram?.(1, 4n, bytes, 0);
		expect(seen.resourceErrors).toEqual([
			"E_INTERNAL: datagram payload missing host reservation",
		]);
		expect(seen.droppedByManager).toBe(0);
	});

	test("a datagram the budget refuses is counted by its session, or by the manager when the session is gone", () => {
		const { host, events, seen } = fakeHost();
		let droppedBySession = 0;
		host.sessionBook.sessions.set(sessionKey(1, 4n), {
			recordDatagramDropped: () => {
				droppedBySession++;
			},
		});
		events.onDatagram?.(1, 4n, bytes, 7);
		events.onDatagram?.(2, 4n, bytes, 8);
		expect({ droppedBySession, byManager: seen.droppedByManager }).toEqual({
			droppedBySession: 1,
			byManager: 1,
		});
	});

	test("a datagram for a session that is gone gives its reservation back", () => {
		let released = 0;
		const { events } = fakeHost(() => ({
			release: () => {
				released++;
			},
		}));
		events.onDatagram?.(1, 4n, bytes, 7);
		expect(released).toBe(1);
	});

	test("stream data without a host reservation is reported", () => {
		const { events, seen } = fakeHost();
		events.onStreamData?.(1, 9, bytes, false, 0);
		expect(seen.resourceErrors).toEqual([
			"E_INTERNAL: stream payload missing host reservation",
		]);
	});

	test("stream data the budget refuses fails the stream's inbound side", () => {
		const { host, events } = fakeHost();
		let failed = 0;
		host.streamRegistry.streams.set(9, {
			_failInboundPressure: () => {
				failed++;
			},
		});
		events.onStreamData?.(1, 9, bytes, false, 7);
		expect(failed).toBe(1);
	});

	test("stream data for a stream that is gone gives its reservation back", () => {
		let released = 0;
		const { events } = fakeHost(() => ({
			release: () => {
				released++;
			},
		}));
		events.onStreamData?.(1, 9, bytes, true, 7);
		expect(released).toBe(1);
	});

	test("a connection close removes every stream of the connection even when one throws on close", () => {
		const { host, events, seen } = fakeHost();
		const boom = new Error("close failed");
		host.onCallbackError = (err) => {
			seen.callbackErrors.push(err);
			throw new Error("reporting failed");
		};
		let siblingClosed = false;
		host.streamRegistry.streams.set(9, {
			conn: 1,
			_closeFromConnection: () => {
				throw boom;
			},
		});
		host.streamRegistry.owners.set(9, { conn: 1, sessionId: 4n });
		host.streamRegistry.streams.set(10, {
			conn: 2,
			_closeFromConnection: () => {},
		});
		host.streamRegistry.streams.set(11, {
			conn: 1,
			_closeFromConnection: () => {
				siblingClosed = true;
			},
		});
		events.onClosed?.(1, 0, "");
		expect(siblingClosed).toBe(true);
		expect(seen.callbackErrors).toEqual([boom]);
		expect([...host.streamRegistry.streams.keys()]).toEqual([10]);
		expect(host.streamRegistry.owners.size).toBe(0);
		expect(seen.releasedConnections).toEqual([1]);
	});

	test("a late session close releases its streams without creating a session", () => {
		const { host, events, seen } = fakeHost();
		const boom = new Error("close failed");
		host.streamRegistry.streams.set(9, {
			_closeFromConnection: () => {
				throw boom;
			},
		});
		host.streamRegistry.owners.set(9, { conn: 1, sessionId: 4n });
		host.streamRegistry.owners.set(11, { conn: 1, sessionId: 5n });
		events.onSessionClosed?.(1, 4n, 0, "", "E_SESSION_CLOSED: refused");
		expect(host.sessionBook.sessions.size).toBe(0);
		expect(seen.callbackErrors).toEqual([boom]);
		expect([...host.streamRegistry.owners.keys()]).toEqual([11]);
		expect(host.streamRegistry.streams.size).toBe(0);
		expect(seen.releasedSessions).toEqual([sessionKey(1, 4n)]);
	});
});
