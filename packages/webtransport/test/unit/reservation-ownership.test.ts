import { expect, test } from "bun:test";
import {
	ManagerReservationBook,
	type ReservationBookHost,
} from "../../src/wasm/manager/manager-reservations.js";

function fixture() {
	let snapshot = "invalid";
	const returned: number[] = [];
	const errors: unknown[] = [];
	let wakes = 0;
	const host: ReservationBookHost = {
		endpoint: {
			releaseHostReservation(token: number) {
				returned.push(token);
				return true;
			},
			governorSnapshot() {
				return snapshot;
			},
		} as ReservationBookHost["endpoint"],
		options: {
			limits: {
				maxQueuedBytesGlobal: 20,
				maxQueuedBytesPerSession: 12,
				maxQueuedBytesPerStream: 8,
			},
		} as ReservationBookHost["options"],
		streamRegistry: {
			owners: new Map([
				[0, { conn: 1, sessionId: 0n }],
				[4, { conn: 1, sessionId: 4n }],
			]),
		},
		onCallbackError: (e) => errors.push(e),
		_wakeDatagramWaiters: () => {
			wakes++;
		},
	};
	return {
		book: new ManagerReservationBook(host),
		errors,
		returned,
		wakes: () => wakes,
		setSnapshot: (value: string) => {
			snapshot = value;
		},
	};
}

test("partial release and session shutdown preserve sibling stream and connection balances", () => {
	const { book: b, returned, wakes, setSnapshot } = fixture();
	const a = b._adoptHostReservation(1, 0, 1, 3);
	const second = b._adoptHostReservation(1, 0, 2, 5);
	b._adoptHostReservation(1, undefined, 3, 4, false, 0n);
	b._adoptHostReservation(1, 4, 4, 6);
	b._adoptHostReservation(2, undefined, 5, 2, false, 0n);
	expect(b.hostQueuedBytesGlobal).toBe(20);
	expect(second?.released, "live sibling token").toBe(false);
	setSnapshot(JSON.stringify({ queuedBytesGlobal: 27, hostTokensActive: 5 }));
	expect(b.resourceSnapshot(), "live host ownership snapshot").toEqual({
		hostReservationsActive: 5,
		hostQueuedBytesGlobal: 20,
		rustQueuedBytesGlobal: 27,
		rustHostTokensActive: 5,
	});
	setSnapshot("invalid");
	expect(b.resourceSnapshot()).toEqual({
		hostReservationsActive: 5,
		hostQueuedBytesGlobal: 20,
		rustQueuedBytesGlobal: 0,
		rustHostTokensActive: 0,
	});
	expect([...b.hostQueuedBytesPerStream]).toEqual([
		[0, 8],
		[4, 6],
	]);
	expect([...b.hostQueuedBytesPerSession]).toEqual([
		["1:0", 12],
		["1:4", 6],
		["2:0", 2],
	]);
	expect(a?.release()).toBe(true);
	expect(returned).toEqual([1]);
	expect(wakes()).toBe(1);
	expect(b.hostQueuedBytesGlobal).toBe(17);
	expect(a?.release()).toBe(false);
	expect(returned).toEqual([1]);
	expect(wakes()).toBe(1);
	expect(b.hostQueuedBytesGlobal).toBe(17);
	expect(b.hostQueuedBytesPerStream.get(0)).toBe(5);
	expect(b._sessionQueuedBytes(1, 0n)).toBe(9);
	expect(b.hostQueuedBytesPerSession.get("1:0")).toBe(9);
	b._releaseSessionHostReservations(1, 0n);
	expect(second?.released).toBe(true);
	expect(b.hostQueuedBytesGlobal).toBe(8);
	expect(wakes()).toBe(3);
	expect([...b.hostQueuedBytesPerStream]).toEqual([[4, 6]]);
	expect([...b.hostQueuedBytesPerSession]).toEqual([
		["1:4", 6],
		["2:0", 2],
	]);
	expect(returned).toEqual([1, 2, 3]);
	b._releaseConnectionHostReservations(1);
	expect(b.hostQueuedBytesGlobal).toBe(2);
	expect(returned).toEqual([1, 2, 3, 4]);
	expect(wakes()).toBe(4);
	expect(b.hostQueuedBytesPerStream.size).toBe(0);
	expect([...b.hostQueuedBytesPerSession]).toEqual([["2:0", 2]]);
	b._releaseConnectionHostReservations(2);
	expect(returned).toEqual([1, 2, 3, 4, 5]);
	expect(wakes()).toBe(5);
	expect(b.hostQueuedBytesPerSession.size).toBe(0);
	expect(b.resourceSnapshot()).toEqual({
		hostReservationsActive: 0,
		hostQueuedBytesGlobal: 0,
		rustQueuedBytesGlobal: 0,
		rustHostTokensActive: 0,
	});
});

test("rejected reservations return only their own token and preserve the original diagnostic", () => {
	const { book: b, returned, errors, wakes } = fixture();
	b._adoptHostReservation(1, 0, 1, 8);
	expect(b._adoptHostReservation(1, 0, 2, 1)).toBeUndefined();
	expect(b.takeResourceError()).toBe(
		"E_QUEUE_FULL: maxQueuedBytesPerStream reached",
	);
	expect(returned).toEqual([2]);
	expect(errors[0]).toBeInstanceOf(Error);
	expect((errors[0] as Error).message, "stream callback diagnostic").toBe(
		"E_QUEUE_FULL: maxQueuedBytesPerStream reached",
	);
	expect(
		b._adoptHostReservation(1, undefined, 3, 5, false, 0n),
	).toBeUndefined();
	expect(b.takeResourceError()).toBe(
		"E_QUEUE_FULL: maxQueuedBytesPerSession reached",
	);
	expect(returned).toEqual([2, 3]);
	expect(errors[1]).toBeInstanceOf(Error);
	expect((errors[1] as Error).message, "session callback diagnostic").toBe(
		"E_QUEUE_FULL: maxQueuedBytesPerSession reached",
	);
	expect(
		b._adoptHostReservation(1, undefined, 4, 13, false, 4n),
	).toBeUndefined();
	expect(b.takeResourceError()).toBe(
		"E_QUEUE_FULL: maxQueuedBytesGlobal reached",
	);
	expect(returned).toEqual([2, 3, 4]);
	expect(errors[2]).toBeInstanceOf(Error);
	expect((errors[2] as Error).message, "global callback diagnostic").toBe(
		"E_QUEUE_FULL: maxQueuedBytesGlobal reached",
	);
	expect(b._adoptHostReservation(1, 42, 5, 1)).toBeUndefined();
	expect(b.takeResourceError()).toBe(
		"E_INTERNAL: payload reservation without a session",
	);
	expect(errors[3]).toBeInstanceOf(Error);
	expect((errors[3] as Error).message, "orphan callback diagnostic").toBe(
		"E_INTERNAL: payload reservation without a session",
	);
	expect(b.takeResourceError()).toBe("");
	expect(errors).toHaveLength(4);
	expect(returned).toEqual([2, 3, 4, 5]);
	expect(wakes()).toBe(0);
	expect(b.hostQueuedBytesGlobal).toBe(8);
	expect(
		[...b.hostQueuedBytesPerStream],
		"stream balance survives refusal",
	).toEqual([[0, 8]]);
	expect([...b.hostQueuedBytesPerSession]).toEqual([["1:0", 8]]);
	b._releaseConnectionHostReservations(1);
	expect(returned).toEqual([2, 3, 4, 5, 1]);
	expect(wakes()).toBe(1);
	expect(b.hostQueuedBytesGlobal).toBe(0);
	expect(b.hostQueuedBytesPerStream.size).toBe(0);
	expect(b.hostQueuedBytesPerSession.size).toBe(0);
});

test("rejected reservations isolate global pressure from local caps", () => {
	const { book: b, returned } = fixture();
	b._adoptHostReservation(1, 0, 1, 8);
	b._adoptHostReservation(1, 4, 2, 6);
	b._adoptHostReservation(2, undefined, 3, 6, false, 0n);
	expect(b.hostQueuedBytesGlobal).toBe(20);
	// A single extra byte is legal for stream 4 and its session (7 of 8 and 12).
	expect(
		b._adoptHostReservation(1, 4, 4, 1),
		"global cap alone",
	).toBeUndefined();
	expect(b.takeResourceError()).toBe(
		"E_QUEUE_FULL: maxQueuedBytesGlobal reached",
	);
	expect(returned).toEqual([4]);
	expect(b.hostQueuedBytesGlobal).toBe(20);
	expect(b.hostQueuedBytesPerStream.get(4)).toBe(6);
	expect(b._sessionQueuedBytes(1, 4n)).toBe(6);
	b._releaseConnectionHostReservations(2);
	expect(b._adoptHostReservation(1, 4, 5, 1)?.released).toBe(false);
	expect(b.hostQueuedBytesGlobal).toBe(15);
	expect(b._sessionQueuedBytes(1, 4n)).toBe(7);
	b._releaseConnectionHostReservations(1);
	expect(returned).toEqual([4, 3, 1, 2, 5]);
	expect(b.hostQueuedBytesGlobal).toBe(0);
});
