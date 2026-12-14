import { WeakRefSet } from "../streams/weak-ref-set.js";
import {
	type ByteController,
	createNativeByteReadable,
	type NativeReadableOwner,
	settleReleased,
} from "./native-readable.js";
import {
	DEMAND_CREDIT,
	type GroupFeedableHandle,
	MAX_KEY,
	type NativeReadGroup,
	pullAnswered,
	readGroupKeyAvailable,
	type Sink,
	settlePull,
	startDrain,
} from "./read-group-diag.js";
import { launchFeeder, runReadGroupPump } from "./read-group-run.js";

export class ReadGroupPump {
	readonly #group: NativeReadGroup;
	readonly #sinks = new Map<number, Sink>();
	/** Readables not read yet, held weakly: until its first read the pump
	 * keeps nothing of a stream, so one the application drops is collected
	 * and its native half finished as for any dropped stream. */
	readonly #unstarted = new WeakRefSet<Sink>();
	/** Keys whose native feeder has not resolved yet (it may outlive its
	 * sink): never reused, and the only keys a cancel is sent for. */
	readonly #feeding = new Set<number>();
	#nextKey = 1;
	#running = false;
	/** Sinks whose feeder has started; the pump runs only while > 0. */
	#active = 0;

	constructor(group: NativeReadGroup) {
		this.#group = group;
	}

	/** Tests: where key allocation resumes (exercises the u32 wrap). */
	setNextKeyForTests(key: number): void {
		this.#nextKey = key;
	}

	/** The next free key, skipping any still attached or still feeding, so a
	 * wrap can never alias a live stream. */
	#allocateKey(): number {
		for (;;) {
			const key = this.#nextKey;
			this.#nextKey = key >= MAX_KEY ? 1 : key + 1;
			if (readGroupKeyAvailable(key, this.#sinks, this.#feeding)) return key;
		}
	}

	/** Bytes crossed into attached readables that no reader has taken yet
	 * (each byte stream's queue). With demand credit this stays at most one
	 * chunk per stream: the one read ahead after a waiting reader took the
	 * last, or the rest of one a BYOB read smaller than it left — the same
	 * bound as the direct pull, and still charged to the receive budgets. */
	heldBytes(): number {
		let held = 0;
		for (const sink of this.#sinks.values()) {
			const desired = (sink.controller as { desiredSize?: number | null })
				?.desiredSize;
			if (typeof desired === "number" && desired < 0) held -= desired;
		}
		return held;
	}

	/** Keys whose native feeder is still running (tests and diagnostics). */
	get feeding(): number {
		return this.#feeding.size;
	}

	/** The native group's queue and live keys (tests and diagnostics). */
	nativeQueue(): { queued: number; queuedBytes: number; liveKeys: number } {
		return {
			queued: this.#group.queued ?? 0,
			queuedBytes: this.#group.queuedBytes ?? 0,
			liveKeys: this.#group.liveKeys ?? 0,
		};
	}

	nativeBatchedEntries(): number {
		return this.#group.batchedEntries ?? 0;
	}

	nativeDataEntries(): number {
		return this.#group.dataEntries ?? 0;
	}

	/** Streams currently attached (tests and diagnostics). */
	get size(): number {
		let unstarted = 0;
		for (const ref of this.#unstarted) {
			if (ref.deref()) unstarted++;
			else this.#unstarted.delete(ref);
		}
		return this.#sinks.size + unstarted;
	}

	/**
	 * Build the readable for one stream. The owner's hooks keep the lifecycle
	 * exactly as the direct readable's (native-readable.ts).
	 *
	 * **Lazy.** Nothing is read at attach: the feeder starts on the readable's
	 * first pull — the first `read()` that finds the queue empty — so a stream
	 * the application never reads holds no read-ahead, exactly as the direct
	 * pull holds none, and a native stream sink (`openReadSink`) can still
	 * claim the handle; starting the feeder marks the stream as read (the
	 * owner's `onRead`), after which a sink is refused with
	 * E_SINK_READ_ACTIVE. Once started, the feeder makes one read per pull
	 * the consumer has outstanding, plus one after each chunk a waiting read
	 * took (see the module docs).
	 *
	 * The pump sets the owner's `released` hook: an owner that releases the
	 * handle (dispose, reset, session close) detaches the stream here, stops
	 * its feeder and settles its readable, read or not.
	 */
	attach(
		handle: GroupFeedableHandle,
		owner: NativeReadableOwner,
	): ReadableStream<Uint8Array> {
		const feed = handle.feedReadGroup;
		if (typeof feed !== "function") return createNativeByteReadable(owner);
		const sink: Sink = {
			key: 0,
			owner,
			controller: null,
			started: false,
			granted: DEMAND_CREDIT,
			delivered: 0,
			wake: null,
		};
		const unstarted = this.#unstarted.add(sink);
		// Released or cancelled before its first read.
		let gone = false;
		owner.released = () => {
			if (sink.started) return this.#released(sink.key);
			if (gone) return false;
			gone = true;
			this.#unstarted.delete(unstarted);
			if (sink.controller) settleReleased(owner, sink.controller);
			return false;
		};
		const startFeeder = () => {
			this.#unstarted.delete(unstarted);
			const key = this.#allocateKey();
			sink.key = key;
			this.#sinks.set(key, sink);
			sink.started = true;
			owner.onRead?.();
			this.#active++;
			launchFeeder({
				group: this.#group,
				feeding: this.#feeding,
				key,
				handle,
				feed,
				fail: (err) => this.#fail(key, err),
			});
			this.#start();
		};
		return new ReadableStream<Uint8Array>(
			{
				type: "bytes",
				start: (controller: ByteController) => {
					sink.controller = controller;
				},
				// A pull means the consumer is waiting on an empty queue. The
				// first one starts the feeder with one read's credit; later ones
				// grant one more read unless the last one is still outstanding.
				pull: (): Promise<void> | undefined => {
					if (!sink.started) {
						if (gone) return undefined;
						if (sink.owner.current() === null) {
							owner.released?.();
							return undefined;
						}
						const answered = pullAnswered(sink);
						startFeeder();
						return answered;
					}
					if (!this.#sinks.has(sink.key)) return undefined;
					this.#demand(sink.key, sink);
					return pullAnswered(sink);
				},
				cancel: (reason: unknown) => {
					// Cancel before detaching (which may stop the pump): a prepared
					// key whose feeder has not claimed it yet is forgotten
					// natively, and a running feeder's queued and late entries are
					// dropped there, so nothing is left for a stopped pump.
					if (sink.started) {
						this.#cancelFeeder(sink.key);
						this.#detach(sink.key);
					} else {
						gone = true;
						this.#unstarted.delete(unstarted);
					}
					owner.onCancel(reason);
				},
			} as unknown as object,
			{ highWaterMark: 0 },
		);
	}

	/** One more read for `key`, unless the last one is still outstanding. */
	#demand(key: number, sink: Sink): void {
		const allowed = sink.granted - sink.delivered;
		if (allowed <= 0) {
			const add = DEMAND_CREDIT - allowed;
			sink.granted += add;
			this.#group.grant(key, add);
		}
	}

	/** Stop a feeder that may still be running. Only keys whose feed has not
	 * resolved are cancelled, so a reused key is never hit. Natively the
	 * cancel also drops the key's queued entries and any its in-flight read
	 * produces later, releasing their reservations (read_group.rs `cancel`),
	 * so a pump that stops because this was its last stream leaves nothing
	 * behind in the group's queue. */
	#cancelFeeder(key: number): void {
		if (this.#feeding.has(key)) this.#group.cancel(key);
	}

	/**
	 * The owner released the handle: detach, stop the feeder, settle. When
	 * the session ended while the feeder's read was outstanding, the feeder
	 * instead reads on to the stream's end (see `released` in
	 * native-readable.ts) and true is returned.
	 */
	#released(key: number): boolean {
		const sink = this.#sinks.get(key);
		if (!sink) return false;
		if (startDrain(sink)) return true;
		// Cancel first: see the readable's cancel.
		if (sink.started) this.#cancelFeeder(key);
		this.#detach(key);
		if (sink.controller) settleReleased(sink.owner, sink.controller);
		return false;
	}

	#detach(key: number): Sink | undefined {
		const sink = this.#sinks.get(key);
		if (!sink) return undefined;
		this.#sinks.delete(key);
		settlePull(sink);
		if (sink.started) {
			this.#active--;
			// Let a pending `next()` resolve so a pump with no feeders left
			// stops and does not hold the event loop open.
			if (this.#active === 0) this.#group.wake();
		}
		return sink;
	}

	/**
	 * Error one stream's readable. `stopFeeder` is set when the failure did
	 * not come from the feeder's own last entry (a delivery that threw), so a
	 * still-running feeder is cancelled instead of parking on credit forever
	 * and pinning its handle.
	 */
	#fail(key: number, err: unknown, stopFeeder = false): void {
		if (stopFeeder && this.#sinks.get(key)?.started) this.#cancelFeeder(key);
		const sink = this.#detach(key);
		if (!sink || sink.owner.current() === null) return;
		try {
			sink.controller?.error(sink.owner.onError(err));
		} catch {
			// The stream already settled by another path.
		}
	}

	#start(): void {
		if (this.#running) return;
		this.#running = true;
		void runReadGroupPump({
			group: this.#group,
			isActive: () => this.#active > 0 || this.#queued() > 0,
			getSink: (key) => this.#sinks.get(key),
			onReleased: (key) => void this.#released(key),
			onDetach: (key) => this.#detach(key),
			onFail: (key, err, stopFeeder) => this.#fail(key, err, stopFeeder),
			onDemand: (key, sink) => this.#demand(key, sink),
			onDone: () => {
				this.#running = false;
				if (this.#active > 0 || this.#queued() > 0) this.#start();
			},
		});
	}

	/** Entries still queued natively (0 for a group without the getter). */
	#queued(): number {
		return this.#group.queued ?? 0;
	}
}
