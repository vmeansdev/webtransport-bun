import { E_INVALID_ARGUMENT } from "../../shared/errors.js";
import { assertKnownKeys } from "../../shared/options/options.js";
import {
	CONNECT_TIME_OPTION_KEYS,
	createW3CMappedError,
	validateW3CWrapOptions,
} from "../../shared/options/w3c-client-options.js";
import type { WasmSession } from "../api.js";
import {
	WasmWebTransport,
	type WasmWebTransportOptions,
	type WebTransportBidirectionalStream,
} from "../facade/wasm-webtransport.js";

/** Stream-open options, as on the native `ServerSession`. */
type PortableStreamOpenOptions = { waitUntilAvailable?: boolean };

/**
 * Only the session's own option reaches the facade underneath, which checks
 * its value; any other key is refused here, as the native session does.
 */
function streamOpenOptions(
	options: PortableStreamOpenOptions | undefined,
	strictW3CErrors: boolean | undefined,
): PortableStreamOpenOptions | undefined {
	assertKnownKeys(options, ["waitUntilAvailable"], undefined, strictW3CErrors);
	return options?.waitUntilAvailable === undefined
		? undefined
		: { waitUntilAvailable: options.waitUntilAvailable };
}

// A raw session has one incoming-stream handler and one datagram handler.
// Session numbers can repeat on different connections. Key ownership by the
// session object so the entry expires with it, even when wrappers are dropped.
type WebSurface = {
	transport: WasmWebTransport;
	strict: boolean;
	readableType: "bytes" | "default";
	incomingDatagrams?: AsyncIterable<Uint8Array>;
};
const surfaces = new WeakMap<
	WasmSession,
	"callbacks" | "creating" | WebSurface
>();

/**
 * Server-session facade over {@link WasmSession}, shaped like the native
 * `ServerSession` so one server codebase runs on either backend.
 *
 * The W3C surface (streams, `incomingDatagrams`, `getStats`) is delegated to a
 * {@link WasmWebTransport} built over the same session, so client and server
 * behaviour cannot drift. That transport is created lazily: constructing one
 * subscribes the session's datagram callback, which would silently displace a
 * caller's own {@link onDatagram} handler.
 */
export class WasmServerSession {
	readonly #session: WasmSession;
	readonly #options: WasmWebTransportOptions;

	constructor(session: WasmSession, options: WasmWebTransportOptions = {}) {
		// Not a W3C constructor: null and unknown keys are refused as on every
		// package option, and the facade's own checks run now rather than on
		// the first stream the session opens.
		assertKnownKeys(options, [
			"strictW3CErrors",
			"datagramsReadableType",
			...CONNECT_TIME_OPTION_KEYS,
		]);
		validateW3CWrapOptions(options);
		this.#session = session;
		this.#options = {
			strictW3CErrors: options.strictW3CErrors,
			datagramsReadableType: options.datagramsReadableType,
		};
	}

	/**
	 * The lazily-built W3C view. Mutually exclusive with the deprecated
	 * callback API, which owns the same single-slot session callbacks.
	 */
	#surface(): WebSurface {
		const owner = surfaces.get(this.#session);
		const strict = this.#options.strictW3CErrors === true;
		const readableType = this.#options.datagramsReadableType ?? "default";
		if (owner === "callbacks") {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				"E_INVALID_ARGUMENT: the deprecated onDatagram/onIncomingStream callbacks and the W3C stream surface are mutually exclusive on one session",
				strict,
			);
		}
		if (owner) {
			if (
				owner === "creating" ||
				owner.strict !== strict ||
				owner.readableType !== readableType
			) {
				throw createW3CMappedError(
					E_INVALID_ARGUMENT,
					"E_INVALID_ARGUMENT: the W3C stream surface is already in use on this session",
					strict,
				);
			}
			return owner;
		}
		surfaces.set(this.#session, "creating");
		try {
			const surface = {
				transport: new WasmWebTransport(this.#session, this.#options, true),
				strict,
				readableType,
			};
			surfaces.set(this.#session, surface);
			return surface;
		} catch (error) {
			surfaces.delete(this.#session);
			throw error;
		}
	}

	#web(): WasmWebTransport {
		return this.#surface().transport;
	}

	#markCallbackUse(): void {
		const owner = surfaces.get(this.#session);
		if (owner && owner !== "callbacks") {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				"E_INVALID_ARGUMENT: the W3C stream surface is already in use on this session",
				this.#options.strictW3CErrors,
			);
		}
		surfaces.set(this.#session, "callbacks");
	}

	/** Session id as a string, matching native `ServerSession.id`. */
	get id(): string {
		return String(this.#session.sessionId);
	}

	/** Remote address of the peer, matching native `ServerSession.peer`. */
	get peer(): { ip: string; port: number } {
		return this.#session.peer;
	}

	get ready(): Promise<void> {
		return this.#session.ready;
	}

	get closed(): Promise<{ code?: number; reason?: string }> {
		return this.#session.closed;
	}

	/**
	 * Resolves when the peer sends WT_DRAIN_SESSION or this session starts
	 * closing, as native `ServerSession.draining` does.
	 */
	get draining(): Promise<void> {
		return this.#session.draining;
	}

	get has0Rtt(): boolean {
		return this.#session.has0Rtt;
	}

	get accepted0Rtt(): boolean {
		return this.#session.accepted0Rtt;
	}

	get handshakeConfirmed(): boolean {
		return this.#session.handshakeConfirmed;
	}

	get maxDatagramSize(): number {
		return this.#session.maxDatagramSize;
	}

	get sessionId(): bigint {
		return this.#session.sessionId;
	}

	/** Underlying callback session. */
	unwrap(): WasmSession {
		return this.#session;
	}

	sendDatagram(data: Uint8Array): Promise<void> {
		return this.#session.sendDatagram(data);
	}

	/**
	 * Datagrams as an async iterable, matching native `incomingDatagrams()`.
	 *
	 * Memoized for the same reason native memoizes: the datagram stream has one
	 * consumer, so repeated calls must hand back the *same* iterable rather than
	 * a second view that would fight over the reader lock.
	 */
	incomingDatagrams(): AsyncIterable<Uint8Array> {
		const surface = this.#surface();
		if (!surface.incomingDatagrams) {
			const readable = surface.transport.datagrams.readable;
			surface.incomingDatagrams = (async function* () {
				const reader = readable.getReader();
				try {
					for (;;) {
						const { done, value } = await reader.read();
						if (done) return;
						if (value) yield value;
					}
				} finally {
					reader.releaseLock();
				}
			})();
		}
		return surface.incomingDatagrams;
	}

	get incomingBidirectionalStreams(): ReadableStream<WebTransportBidirectionalStream> {
		return this.#web().incomingBidirectionalStreams;
	}

	get incomingUnidirectionalStreams(): ReadableStream<
		ReadableStream<Uint8Array>
	> {
		return this.#web().incomingUnidirectionalStreams;
	}

	async createBidirectionalStream(
		options?: PortableStreamOpenOptions,
	): Promise<WebTransportBidirectionalStream> {
		return this.#web().createBidirectionalStream(
			streamOpenOptions(options, this.#options.strictW3CErrors),
		);
	}

	async createUnidirectionalStream(
		options?: PortableStreamOpenOptions,
	): Promise<WritableStream<Uint8Array>> {
		return this.#web().createUnidirectionalStream(
			streamOpenOptions(options, this.#options.strictW3CErrors),
		);
	}

	/** Quinn-backed connection counters, matching the W3C client `getStats()`. */
	getStats(): ReturnType<WasmWebTransport["getStats"]> {
		return this.#web().getStats();
	}

	/**
	 * @deprecated Use {@link incomingDatagrams} instead. Kept for the original
	 * callback-style wasm session API; cannot be combined with the W3C surface.
	 */
	onDatagram(
		cb: (data: Uint8Array, reservation?: { release(): void }) => void,
		options?: { retainReservation?: boolean },
	): void {
		this.#markCallbackUse();
		this.#session.onDatagram(cb, options);
	}

	/**
	 * @deprecated Use {@link incomingBidirectionalStreams} /
	 * {@link incomingUnidirectionalStreams} instead.
	 */
	onIncomingStream(
		cb: (stream: ReturnType<WasmSession["createBidirectionalStream"]>) => void,
	): void {
		this.#markCallbackUse();
		this.#session.onIncomingStream(cb);
	}

	metricsSnapshot(): {
		datagramsIn: number;
		datagramsOut: number;
		streamsActive: number;
		queuedBytes: number;
		streamWriteWaitCount: number;
		streamWriteTimeoutCount: number;
		streamsIdle?: number;
	} {
		return this.#session.metricsSnapshot();
	}

	close(info?: { code?: number; reason?: string }): void {
		this.#session.close(info);
	}

	drain(): void {
		this.#session.drain();
	}
}

/** Wrap an accepted wasm session as a ServerSession-like facade. */
export function toWasmServerSession(
	session: WasmSession,
	options?: WasmWebTransportOptions,
): WasmServerSession {
	return new WasmServerSession(session, options);
}
