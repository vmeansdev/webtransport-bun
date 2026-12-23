import {
	E_LIMIT_EXCEEDED,
	E_SESSION_CLOSED,
	WebTransportError,
} from "../../shared/errors.js";
import type { ErrorCode } from "../../shared/types.js";
import type {
	NativeBidiStreamHandle,
	NativeSendStreamHandle,
	NativeSessionHandle,
} from "../addon-types.js";
import { toWebTransportError } from "../error-helpers.js";
import { registerSessionWebStreams } from "../server/server-internals.js";
import {
	disposeHandlesAfter,
	type NativeDisposable,
	SessionStreams,
} from "../streams/session-streams.js";
import {
	adoptOpenedStream,
	boundNativeCapacityWait,
	openStreamWithWait,
} from "../streams/stream-open.js";
import { WeakRefSet } from "../streams/weak-ref-set.js";
import {
	createServerBidiWebStreams,
	createServerSendWebStream,
} from "../streams/web-streams-server-bidi.js";
import type { ServerStreamResource } from "../streams/web-streams-server-resource.js";
import type { StreamOpenOptions } from "../types/types-session.js";
import type { SessionIdleStreams } from "./session-idle.js";
import { unwrapNative, type NativeFailure } from "../native-failure.js";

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
	readonly #webHandles = new WeakRefSet<NativeDisposable>();
	// A read sink can keep the native handle after its W3C resource is collected.
	readonly #webResources = new WeakMap<
		WeakRef<NativeDisposable>,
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
		let alreadyRefused = false;
		const open = async () => {
			try {
				const result =
					kind === "bidi"
						? await this.nativeHandle.createBidiStream(alreadyRefused)
						: await this.nativeHandle.createUniStream(alreadyRefused);
				return unwrapNative<NativeBidiStreamHandle | NativeSendStreamHandle>(
					result,
				);
			} catch (err) {
				// Only a refusal at our own cap charged this counter; one for
				// want of peer credit is not a local refusal.
				const { code, noPeerCredit } = err as Partial<NativeFailure>;
				if (code === E_LIMIT_EXCEEDED && !noPeerCredit) {
					alreadyRefused = true;
				}
				throw err;
			}
		};
		try {
			return await openStreamWithWait(
				this.idle.reportRefusals(open),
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
				const handle = (await this.open(
					"bidi",
					options,
				)) as NativeBidiStreamHandle;
				return this.#trackWeb(handle, (onDisposed) => {
					const { resource, stream } = createServerBidiWebStreams(
						handle,
						onDisposed,
					);
					return { resource, value: stream };
				});
			},
			createUnidirectionalStream: async (options) => {
				const handle = (await this.open(
					"uni",
					options,
				)) as NativeSendStreamHandle;
				return this.#trackWeb(handle, (onDisposed) => {
					const { resource, writable } = createServerSendWebStream(
						handle,
						onDisposed,
					);
					return { resource, value: writable };
				});
			},
		});
	}

	/** The session ended: end every stream it opened that is still live. */
	end(): void {
		const orphaned: WeakRef<NativeDisposable>[] = [];
		for (const ref of this.#webHandles) {
			const resource = this.#webResources.get(ref)?.deref();
			this.#webResources.delete(ref);
			if (resource) resource.endWithSession(this.wireAfter);
			else orphaned.push(ref);
		}
		this.#webHandles.clear();
		disposeHandlesAfter(this.wireAfter, orphaned);
		this.nodeStreams.end(this.wireAfter);
	}

	#trackWeb<T>(
		handle: NativeDisposable,
		wrap: (onDisposed: (resource: ServerStreamResource) => void) => {
			resource: ServerStreamResource;
			value: T;
		},
	): T {
		return adoptOpenedStream(() => {
			let ref: WeakRef<NativeDisposable> | undefined;
			const { resource, value } = wrap((r) => {
				if (ref) {
					this.#webHandles.delete(ref);
					this.#webResources.delete(ref);
				}
				this.idle.delete(r.activity);
			});
			if (this.isClosed()) {
				resource.endWithSession(this.wireAfter);
			} else {
				ref = this.#webHandles.add(handle);
				this.#webResources.set(ref, new WeakRef(resource));
				// Either half can outlive the application-facing bidi pair.
				this.idle.add(resource.activity, resource);
			}
			return value;
		}, this.isClosed);
	}
}
