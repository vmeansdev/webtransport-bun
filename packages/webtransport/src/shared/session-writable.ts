import { E_SESSION_CLOSED, WebTransportError } from "./errors.js";
import { createW3CMappedError } from "./options/w3c-client-options.js";

type Subscription = () => void;
// A source may have multiple adapters. Do not retain completed streams via
// reactions on a session-wide promise, or displace receive-half listeners.
const subscribers = new WeakMap<object, Set<Subscription>>();

export function endSessionWriters(source: object): void {
	const listeners = subscribers.get(source);
	if (!listeners) return;
	subscribers.delete(source);
	for (const notify of listeners) notify();
}

// Waiting on the original closed promise keeps its writer alive. Neither a
// session nor this table roots a forgotten promise or an abandoned writer.
const pendingOwners = new WeakMap<Promise<void>, SessionWriter>();
function watchOwner(promise: Promise<void>, owner: SessionWriter) {
	if (pendingOwners.has(promise)) return;
	pendingOwners.set(promise, owner);
	const settled = () => {
		pendingOwners.delete(promise);
	};
	void promise.then(settled, settled);
}

// A Web Streams close on an already errored writer normally rejects with
// TypeError. Preserve the session error promised by the transport facade,
// including when close is the first operation after session teardown.
class SessionWriter extends WritableStreamDefaultWriter<Uint8Array> {
	override get closed(): Promise<void> {
		const promise = super.closed;
		watchOwner(promise, this);
		return promise;
	}

	override releaseLock(): void {
		const previous = super.closed;
		super.releaseLock();
		pendingOwners.delete(previous);
	}

	override async close(): Promise<void> {
		if (this.desiredSize === null) {
			try {
				await this.closed;
			} catch (error) {
				if (
					error instanceof WebTransportError &&
					error.code === E_SESSION_CLOSED
				)
					throw error;
			}
		}
		return super.close();
	}
}

class SessionWritable extends WritableStream<Uint8Array> {
	constructor(
		sink: ConstructorParameters<typeof WritableStream<Uint8Array>>[0],
		private readonly sessionFailure: () => WebTransportError | undefined,
	) {
		super(sink);
	}

	override close(): Promise<void> {
		const failure = this.sessionFailure();
		if (failure && !this.locked) return Promise.reject(failure);
		return super.close();
	}

	override getWriter() {
		return new SessionWriter(this);
	}
}

interface SendSink {
	write(chunk: Uint8Array): Promise<void>;
	close(): Promise<void>;
	abort(reason: unknown): void;
}

export function sessionWritable(
	source: object,
	ended: boolean,
	strict: boolean,
	sink: SendSink,
): WritableStream<Uint8Array> {
	let notify: Subscription;
	let terminal: WebTransportError | undefined;
	function detach() {
		const listeners = subscribers.get(source);
		if (listeners?.delete(notify) && !listeners.size)
			subscribers.delete(source);
	}
	function fail(error: unknown): never {
		detach();
		throw error;
	}
	return new SessionWritable(
		{
			start(controller) {
				notify = () => {
					terminal = createW3CMappedError(
						E_SESSION_CLOSED,
						"E_SESSION_CLOSED: the stream's session has ended",
						strict,
					);
					controller.error(terminal);
				};
				if (ended) return notify();
				let listeners = subscribers.get(source);
				if (!listeners) {
					listeners = new Set();
					subscribers.set(source, listeners);
				}
				listeners.add(notify);
			},
			write(chunk) {
				try {
					return sink.write(chunk).catch(fail);
				} catch (error) {
					return fail(error);
				}
			},
			async close() {
				try {
					await sink.close();
				} finally {
					detach();
				}
			},
			abort(reason) {
				detach();
				return sink.abort(reason);
			},
		},
		() => terminal,
	);
}
