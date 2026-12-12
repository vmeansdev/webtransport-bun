import {
	E_SESSION_CLOSED,
	unwrapNativeValue,
	WebTransportError,
} from "../../shared/errors.js";
import { registerSessionWebStreams } from "../server/server-internals.js";
import { SessionStreams } from "../streams/streams.js";
import type { ErrorCode } from "../../shared/types.js";
import type {
	NativeBidiStreamHandle,
	NativeSendStreamHandle,
	NativeSessionHandle,
} from "../addon-types.js";
import { toWebTransportError } from "../error-helpers.js";
import type { SessionIdleStreams } from "./session-idle.js";
import {
	adoptOpenedStream,
	boundNativeCapacityWait,
	openStreamWithWait,
} from "../streams/stream-open.js";
import type { StreamOpenOptions } from "../types/types-session.js";
import {
	createServerBidiWebStreams,
	createServerSendWebStream,
} from "../streams/web-streams-server-bidi.js";
import type { ServerStreamResource } from "../streams/web-streams-server-resource.js";

/**
 * The streams a server session opens itself, held until they finish or the
 * session ends: as Node streams (the root `ServerSession` surface) and as W3C
 * pairs (`/portable`), like the accepted ones.
 *
 * @internal
 */
export class ServerSessionStreams {
	/**
	 * Held weakly: a W3C stream the application drops is collected, and the
	 * collector finishes its native send half, as for the Node streams.
	 */
	readonly #webStreams = new Set<WeakRef<ServerStreamResource>>();
	readonly #webStreamRefs = new WeakMap<
		ServerStreamResource,
		WeakRef<ServerStreamResource>
	>();
	readonly nodeStreams: SessionStreams;

	constructor(
		private readonly nativeHandle: NativeSessionHandle,
		private readonly streamOpenWaitTimeoutMs: number,
		private readonly isClosed: () => boolean,
		/** Learns of every stream handed to the application, and of its end. */
		private readonly idle: SessionIdleStreams,
		/** The session's closed promise: the streams' wire teardown and their
		 * native handles' disposal wait for it. */
		private readonly wireAfter: Promise<unknown>,
	) {
		this.nodeStreams = new SessionStreams(idle);
	}

	/** Open a native stream, waiting for a slot under `waitUntilAvailable`. */
	async open(
		kind: "bidi" | "uni",
		options?: StreamOpenOptions,
	): Promise<unknown> {
		if (this.isClosed())
			throw new WebTransportError(E_SESSION_CLOSED as ErrorCode);
		const open =
			kind === "bidi"
				? () => this.nativeHandle.createBidiStream()
				: () => this.nativeHandle.createUniStream();
		try {
			return await openStreamWithWait(
				this.idle.reportRefusals(() => open().then(unwrapNativeValue)),
				options,
				this.streamOpenWaitTimeoutMs,
				this.isClosed,
				boundNativeCapacityWait(this.nativeHandle, kind),
			);
		} catch (err) {
			throw toWebTransportError(err);
		}
	}

	/**
	 * Hand an opened Node stream to the session; see {@link adoptOpenedStream}.
	 * Its native handle is disposed once the session has ended, so a stream
	 * the application still holds gives back its slot then, not at GC.
	 */
	adoptNode<T extends Parameters<SessionStreams["track"]>[0]>(
		stream: T,
		nativeStream: NativeBidiStreamHandle | NativeSendStreamHandle,
	): T {
		return adoptOpenedStream(
			() => this.nodeStreams.track(stream, nativeStream),
			this.isClosed,
		);
	}

	/** Give `session` the W3C stream opens `/portable` uses. */
	registerWebOpens(session: object): void {
		registerSessionWebStreams(session, {
			createBidirectionalStream: async (options) => {
				const handle = await this.open("bidi", options);
				return this.#trackWeb((onDisposed) => {
					const { resource, stream } = createServerBidiWebStreams(
						handle as NativeBidiStreamHandle,
						onDisposed,
					);
					return { resource, value: stream };
				});
			},
			createUnidirectionalStream: async (options) => {
				const handle = await this.open("uni", options);
				return this.#trackWeb((onDisposed) => {
					const { resource, writable } = createServerSendWebStream(
						handle as NativeSendStreamHandle,
						onDisposed,
					);
					return { resource, value: writable };
				});
			},
		});
	}

	/** The session ended: end every stream it opened that is still live. */
	end(): void {
		for (const ref of this.#webStreams)
			ref.deref()?.endWithSession(this.wireAfter);
		this.#webStreams.clear();
		this.nodeStreams.end(this.wireAfter);
	}

	#trackWeb<T>(
		wrap: (onDisposed: (resource: ServerStreamResource) => void) => {
			resource: ServerStreamResource;
			value: T;
		},
	): T {
		return adoptOpenedStream(() => {
			const { resource, value } = wrap((r) => {
				const ref = this.#webStreamRefs.get(r);
				if (ref) this.#webStreams.delete(ref);
				this.idle.delete(r.activity);
			});
			if (this.isClosed()) {
				resource.endWithSession(this.wireAfter);
			} else {
				const ref = new WeakRef(resource);
				this.#webStreamRefs.set(resource, ref);
				this.#webStreams.add(ref);
				this.idle.add(resource.activity, value as object);
			}
			return value;
		}, this.isClosed);
	}
}
