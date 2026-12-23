import type { NativeFailure } from "../../src/native/native-failure.js";
import type { __TESTING__ } from "../../src/internal.js";
import { readWithTimeout } from "./harness.js";

export type Value = Uint8Array | NativeFailure | null;
export type Owner = Parameters<
	typeof __TESTING__.createNativeByteReadableForTests
>[0];

/** A handle whose reads resolve only when the test says so. */
export function scriptedHandle() {
	const pending: Array<(v: Value | Error) => void> = [];
	let reads = 0;
	const handle = {
		read: () => {
			reads++;
			return new Promise<Value>((resolve, reject) => {
				pending.push((v) => (v instanceof Error ? reject(v) : resolve(v)));
			});
		},
	};
	return {
		handle,
		get reads() {
			return reads;
		},
		get inFlight() {
			return pending.length;
		},
		settle(v: Value | Error) {
			const next = pending.shift();
			if (!next) throw new Error("no read in flight");
			next(v);
		},
	};
}

export function ownerFor(handle: { read(): Promise<Value> }) {
	const events: string[] = [];
	let current: typeof handle | null = handle;
	const owner: Owner = {
		current: () => current,
		onBytes: (n) => events.push(`bytes:${n}`),
		onEnd: () => events.push("end"),
		onError: (err) => {
			events.push(`error:${(err as Error).message}`);
			current = null;
			return new Error(`mapped:${(err as Error).message}`);
		},
		onCancel: (reason) => events.push(`cancel:${String(reason)}`),
	};
	return {
		owner,
		events,
		release: () => {
			current = null;
			owner.released?.();
		},
	};
}

export const tick = () => new Promise((r) => setTimeout(r, 0));

/** Every stream wait carries its own labelled deadline: a lost wake fails the
 * operation that lost it, by name, not the test at its coarse timeout. */
export function within<T>(p: Promise<T>, label: string, ms = 2000): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	return Promise.race([
		p.finally(() => clearTimeout(timer)),
		new Promise<never>((_, reject) => {
			timer = setTimeout(
				() => reject(new Error(`timed out after ${ms} ms: ${label}`)),
				ms,
			);
		}),
	]);
}

export const READ_MS = 2000;

/** A read the test starts only to make a pump attach a stream and never
 * waits for. It stays bounded; a timeout here is not the test's verdict. */
export function abandonedRead(
	reader: Parameters<typeof readWithTimeout<Uint8Array>>[0],
) {
	return readWithTimeout(reader, READ_MS, "abandoned read").catch(() => {});
}

/** A group whose `next()` resolves when the test pushes entries. */
export function fakeGroup(onDelivery?: (entries: number) => void) {
	const grants: Array<[number, number]> = [];
	const prepares: Array<[number, number]> = [];
	const cancels: number[] = [];
	let failPrepare = false;
	let wakes = 0;
	let waiter: ((v: Array<number | Value> | null) => void) | null = null;
	let backlog: Array<number | Value> = [];
	const cancelled = new Set<number>();
	let max = 4096;
	const order: string[] = [];
	let closed = false;
	const flush = () => {
		if (!waiter) return;
		if (closed) {
			const w = waiter;
			waiter = null;
			w(null);
			return;
		}
		if (backlog.length === 0) return;
		const w = waiter;
		waiter = null;
		// Like native `next(maxEntries)`: at most `max` entries per crossing.
		const out = backlog.slice(0, max * 2);
		backlog = backlog.slice(max * 2);
		onDelivery?.(out.length / 2);
		w(out);
	};
	const group = {
		id: 7,
		next: (maxEntries: number) =>
			new Promise<Array<number | Value> | null>((resolve) => {
				max = maxEntries;
				waiter = resolve;
				flush();
			}),
		get queued() {
			return backlog.length >> 1;
		},
		prepare: (key: number, credit: number) => {
			if (failPrepare) throw new Error("E_INVALID_ARGUMENT: key already live");
			prepares.push([key, credit]);
		},
		grant: (key: number, bytes: number) => grants.push([key, bytes]),
		// Models read_group.rs: a cancel drops the key's queued entries, and
		// entries its feeder produces afterwards never land.
		cancel: (key: number) => {
			cancels.push(key);
			order.push(`cancel:${key}`);
			cancelled.add(key);
			const kept: Array<number | Value> = [];
			for (let i = 0; i + 1 < backlog.length; i += 2)
				if (backlog[i] !== key)
					kept.push(backlog[i] as number, backlog[i + 1] as Value);
			backlog = kept;
		},
		wake: () => {
			wakes++;
			order.push("wake");
			if (waiter) {
				const w = waiter;
				waiter = null;
				w([]);
			}
		},
		close: () => {
			closed = true;
			flush();
		},
	};
	return {
		group,
		grants,
		prepares,
		cancels,
		failPrepare() {
			failPrepare = true;
		},
		get wakes() {
			return wakes;
		},
		get parked() {
			return waiter !== null;
		},
		order,
		/** Entries queued and not yet taken by `next()`. */
		get queued() {
			return backlog.length >> 1;
		},
		/** Queue entries without resolving a pending `next()` (they were
		 * queued while the pump was between crossings). */
		enqueue(...entries: Array<number | Value>) {
			for (let i = 0; i + 1 < entries.length; i += 2)
				backlog.push(entries[i] as number, entries[i + 1] as Value);
		},
		push(...entries: Array<number | Value>) {
			for (let i = 0; i + 1 < entries.length; i += 2)
				if (!cancelled.has(entries[i] as number))
					backlog.push(entries[i] as number, entries[i + 1] as Value);
			flush();
		},
	};
}

export function feedable() {
	const feeds: Array<[number, number, number]> = [];
	let finish: (failure: NativeFailure | null) => void = () => {};
	return {
		feeds,
		handle: {
			feedReadGroup: (g: number, key: number, max: number) => {
				feeds.push([g, key, max]);
				return new Promise<NativeFailure | null>((r) => {
					finish = r;
				});
			},
		},
		finish: (failure: NativeFailure | null) => finish(failure),
	};
}

// Every wait in the child scripts below carries its own deadline, so a lost
// event fails the operation that lost it, by name, instead of the whole
// test at its coarse timeout.
export const guardSrc = `
	const guard = (p, ms, label) => {
		let t;
		return Promise.race([
			Promise.resolve(p).finally(() => clearTimeout(t)),
			new Promise((_, reject) => {
				t = setTimeout(() => reject(new Error("timed out after " + ms + " ms: " + label)), ms);
			}),
		]);
	};
`;
