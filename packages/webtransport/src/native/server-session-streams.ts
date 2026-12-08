import {
	E_SESSION_CLOSED,
	unwrapNativeValue,
	WebTransportError,
} from "../errors.js";
import { registerSessionWebStreams } from "../server-internals.js";
import { SessionStreams } from "../streams.js";
import type { ErrorCode } from "../types.js";
import type {
	NativeBidiStreamHandle,
	NativeSendStreamHandle,
	NativeSessionHandle,
} from "./addon-types.js";
import { toWebTransportError } from "./error-helpers.js";
import {
	adoptOpenedStream,
	boundNativeCapacityWait,
	openStreamWithWait,
} from "./stream-open.js";
import type { StreamOpenOptions } from "./types-session.js";
import {
	createServerBidiWebStreams,
	createServerSendWebStream,
} from "./web-streams-server-bidi.js";
import type { ServerStreamResource } from "./web-streams-server-resource.js";

/**
 * The streams a server session opens itself, held until they finish or the
 * session ends: as Node streams (the root `ServerSession` surface) and as W3C
 * pairs (`/portable`), like the accepted ones.
 *
 * @internal
 */
export class ServerSessionStreams {
	readonly #webStreams = new Set<ServerStreamResource>();
	readonly nodeStreams = new SessionStreams();

	constructor(
		private readonly nativeHandle: NativeSessionHandle,
		private readonly streamOpenWaitTimeoutMs: number,
		private readonly isClosed: () => boolean,
		/** The session's closed promise: the streams' wire teardown waits for it. */
		private readonly wireAfter?: Promise<unknown>,
	) {}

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
				() => open().then(unwrapNativeValue),
				options,
				this.streamOpenWaitTimeoutMs,
				this.isClosed,
				boundNativeCapacityWait(this.nativeHandle, kind),
			);
		} catch (err) {
			throw toWebTransportError(err);
		}
	}

	/** Hand an opened Node stream to the session; see {@link adoptOpenedStream}. */
	adoptNode<T extends Parameters<SessionStreams["track"]>[0]>(stream: T): T {
		return adoptOpenedStream(
			() => this.nodeStreams.track(stream),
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
		for (const stream of this.#webStreams)
			stream.endWithSession(this.wireAfter);
		this.#webStreams.clear();
		this.nodeStreams.end();
	}

	#trackWeb<T>(
		wrap: (onDisposed: (resource: ServerStreamResource) => void) => {
			resource: ServerStreamResource;
			value: T;
		},
	): T {
		return adoptOpenedStream(() => {
			const { resource, value } = wrap((r) => this.#webStreams.delete(r));
			if (this.isClosed()) resource.endWithSession(this.wireAfter);
			else this.#webStreams.add(resource);
			return value;
		}, this.isClosed);
	}
}
