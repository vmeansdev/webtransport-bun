import { validateCloseInfo } from "../close-info.js";
import { E_SESSION_CLOSED, type WebTransportError } from "../errors.js";
import { type SendPolicy, SendScheduler } from "../send-scheduler.js";
import type {
	ErrorCode,
	WebTransportCloseInfo,
	WebTransportCongestionControl,
} from "../types.js";
import {
	createW3CMappedError as createMappedError,
	validateW3CWrapOptions,
} from "../w3c-client-options.js";
import {
	connectNativeClient,
	sessionCongestionControl,
} from "./client-connect.js";
import { toCloseInfo, toWebTransportError } from "./error-helpers.js";
import type {
	WebTransportClientOptions,
	WebTransportWrapOptions,
} from "./types-client-options.js";
import { DEFAULT_LIMITS } from "./types-limits.js";
import type { WebTransportConnectionStats } from "./types-metrics.js";
import type { ClientSession } from "./types-session.js";
import {
	mapToClientOptions,
	validateW3CConstructorUrl,
} from "./validate-client.js";
import {
	createDatagramStreams,
	type WebTransportDatagramDuplexStream,
	WebTransportSendGroup,
	type WebTransportState,
} from "./w3c-datagrams.js";
import {
	createIncomingBidiStreams,
	createIncomingUniStreams,
} from "./web-streams-node.js";
import {
	buildTransportConnectionStats,
	type FacadeStreamCreateOptions,
	openFacadeBidiStream,
	openFacadeUniStream,
	resolveTransportSendPolicy,
	wireConnectLifecycle,
	wireDrainingSignals,
} from "./webtransport-facade-helpers.js";

/** Browser-style (W3C WebTransport) client facade backed by the native addon. */
export class WebTransport {
	static readonly supportsReliableOnly = false;

	readonly #sessionPromise: Promise<ClientSession>;
	readonly #ready: Promise<void>;
	readonly #closed: Promise<WebTransportCloseInfo>;
	readonly #draining: Promise<void>;
	#drainingResolve!: () => void;
	#session: ClientSession | null = null;
	#state: WebTransportState;
	#pendingCloseInfo: WebTransportCloseInfo | null = null;
	#failConnecting: ((err: WebTransportError) => void) | null = null;
	#closedWhileConnecting = false;
	#datagramsCache: WebTransportDatagramDuplexStream | null = null;
	readonly #datagramsReadableType: "bytes" | "default";
	#incomingBidiCache: ReadableStream<{
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	}> | null = null;
	#incomingUniCache: ReadableStream<ReadableStream<Uint8Array>> | null = null;
	readonly #sendScheduler = new SendScheduler();
	#nextSendGroupId = 1;
	readonly #sendGroupBytesSent = new Map<number, number>();
	readonly #connStats = {
		bytesSent: 0,
		bytesReceived: 0,
		datagramsOut: 0,
		datagramsIn: 0,
	};
	readonly #congestionControl: WebTransportCongestionControl;
	#strictW3CErrors = false;
	readonly #configuredMaxDatagramSize: number;

	constructor(session: ClientSession, options?: WebTransportWrapOptions);
	// Last, so ConstructorParameters<typeof WebTransport> is the W3C one.
	constructor(url: string, options?: WebTransportClientOptions);
	constructor(
		urlOrSession: string | ClientSession,
		options?: WebTransportClientOptions | WebTransportWrapOptions,
	) {
		if (typeof urlOrSession === "string") {
			const urlOptions = options as WebTransportClientOptions | undefined;
			this.#configuredMaxDatagramSize =
				urlOptions?.limits?.maxDatagramSize ?? DEFAULT_LIMITS.maxDatagramSize;
			this.#datagramsReadableType =
				urlOptions?.datagramsReadableType ?? "default";
			this.#congestionControl = urlOptions?.congestionControl ?? "default";
			this.#strictW3CErrors = urlOptions?.strictW3CErrors ?? false;
			validateW3CConstructorUrl(urlOrSession, this.#strictW3CErrors);
			this.#sessionPromise = connectNativeClient(
				urlOrSession,
				mapToClientOptions(urlOptions),
				false,
			);
			this.#state = "connecting";
			const lifecycle = wireConnectLifecycle({
				sessionPromise: this.#sessionPromise,
				getState: () => this.#state,
				setState: (state) => {
					this.#state = state;
				},
				setSession: (session) => {
					this.#session = session;
				},
				getPendingCloseInfo: () => this.#pendingCloseInfo,
				isClosedWhileConnecting: () => this.#closedWhileConnecting,
				setFailConnecting: (fn) => {
					this.#failConnecting = fn;
				},
			});
			this.#ready = lifecycle.ready;
			this.#closed = lifecycle.closed;
		} else {
			validateW3CWrapOptions(options);
			this.#configuredMaxDatagramSize = DEFAULT_LIMITS.maxDatagramSize;
			this.#datagramsReadableType = options?.datagramsReadableType ?? "default";
			this.#congestionControl =
				sessionCongestionControl.get(urlOrSession) ?? "default";
			this.#strictW3CErrors = options?.strictW3CErrors ?? false;
			this.#sessionPromise = Promise.resolve(urlOrSession);
			this.#session = urlOrSession;
			this.#state = "connected";
			this.#ready = urlOrSession.ready;
			this.#closed = urlOrSession.closed.then((info) => {
				this.#state = "closed";
				return toCloseInfo(info);
			});
		}
		this.#draining = new Promise<void>((r) => {
			this.#drainingResolve = r;
		});
		wireDrainingSignals(this.#closed, this.#sessionPromise, () =>
			this.#drainingResolve?.(),
		);
	}

	get ready(): Promise<void> {
		return this.#ready;
	}

	get closed(): Promise<WebTransportCloseInfo> {
		return this.#closed;
	}

	get draining(): Promise<void> {
		return this.#draining;
	}

	get congestionControl(): WebTransportCongestionControl {
		return this.#congestionControl;
	}

	createSendGroup(): WebTransportSendGroup {
		return WebTransportSendGroup._create(this, this.#nextSendGroupId++);
	}

	get datagrams(): WebTransportDatagramDuplexStream {
		this.#datagramsCache ??= createDatagramStreams(
			this,
			this.#datagramsReadableType,
		);
		return this.#datagramsCache;
	}

	get incomingBidirectionalStreams(): ReadableStream<{
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	}> {
		this.#incomingBidiCache ??= createIncomingBidiStreams(this);
		return this.#incomingBidiCache;
	}

	get incomingUnidirectionalStreams(): ReadableStream<
		ReadableStream<Uint8Array>
	> {
		this.#incomingUniCache ??= createIncomingUniStreams(this);
		return this.#incomingUniCache;
	}

	async createBidirectionalStream(
		options?: FacadeStreamCreateOptions,
	): Promise<{
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	}> {
		const policy = this._resolveSendPolicy(options);
		return openFacadeBidiStream({
			state: this.#state,
			sessionPromise: this.#sessionPromise,
			scheduler: this.#sendScheduler,
			policy,
			options,
			onSent: (bytes) => this.#recordSent(policy.groupId, bytes),
			onReceived: (bytes) => this._recordIncomingStreamBytes(bytes),
			strictW3CErrors: this.#strictW3CErrors,
		});
	}

	async createUnidirectionalStream(
		options?: FacadeStreamCreateOptions,
	): Promise<WritableStream<Uint8Array>> {
		const policy = this._resolveSendPolicy(options);
		return openFacadeUniStream({
			state: this.#state,
			sessionPromise: this.#sessionPromise,
			scheduler: this.#sendScheduler,
			policy,
			options,
			onSent: (bytes) => this.#recordSent(policy.groupId, bytes),
			strictW3CErrors: this.#strictW3CErrors,
		});
	}

	#recordSent(groupId: number, bytes: number): void {
		this.#connStats.bytesSent += bytes;
		this._recordSendGroupBytes(groupId, bytes);
	}

	async getStats(): Promise<WebTransportConnectionStats> {
		return buildTransportConnectionStats(
			this.#state,
			this.#sessionPromise,
			this.#connStats,
		);
	}

	close(info?: WebTransportCloseInfo): void {
		validateCloseInfo(info, this.#strictW3CErrors, "closeCode");
		this.#drainingResolve();
		if (this.#state === "closed" || this.#state === "failed") return;
		if (info) this.#pendingCloseInfo = info;
		if (this.#state === "connecting" && this.#failConnecting) {
			this.#closedWhileConnecting = true;
			this.#failConnecting(
				createMappedError(
					E_SESSION_CLOSED as ErrorCode,
					"E_SESSION_CLOSED: close() was called before the session was established",
					this.#strictW3CErrors,
				),
			);
			return;
		}
		if (this.#state === "connected") this.#state = "draining";
		if (this.#session) {
			this.#session.close({ code: info?.closeCode, reason: info?.reason });
		}
	}

	/** @internal */
	async _getSession(): Promise<ClientSession> {
		return this.#sessionPromise;
	}

	/** @internal */
	_getMaxDatagramSize(): number {
		const s = this.#session as unknown as {
			_maxDatagramSize?: () => number | null;
		} | null;
		return s?._maxDatagramSize?.() ?? this.#configuredMaxDatagramSize;
	}

	/** @internal */
	_getState(): WebTransportState {
		return this.#state;
	}

	/** @internal */
	_isStrictW3CErrors(): boolean {
		return this.#strictW3CErrors;
	}

	/** @internal */
	_resolveSendPolicy(options?: FacadeStreamCreateOptions): SendPolicy {
		return resolveTransportSendPolicy(this, options);
	}

	/** @internal */
	_recordSendGroupBytes(groupId: number, bytes: number): void {
		this.#sendGroupBytesSent.set(
			groupId,
			(this.#sendGroupBytesSent.get(groupId) ?? 0) + bytes,
		);
	}

	/** @internal */
	async _getSendGroupStats(groupId: number): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}> {
		return { bytesSent: this.#sendGroupBytesSent.get(groupId) ?? 0 };
	}

	/** @internal */
	async _sendDatagramWithPolicy(
		chunk: Uint8Array,
		policy: SendPolicy,
	): Promise<void> {
		await this.#sendScheduler.enqueue(policy, async () => {
			const s = await this.#sessionPromise;
			if (chunk.byteLength > this._getMaxDatagramSize()) return;
			await s.sendDatagram(chunk).catch((err: unknown) => {
				throw toWebTransportError(err, this.#strictW3CErrors);
			});
			this.#connStats.bytesSent += chunk.byteLength;
			this.#connStats.datagramsOut += 1;
			this._recordSendGroupBytes(policy.groupId, chunk.byteLength);
		});
	}

	/** @internal */
	_recordIncomingDatagram(chunk: Uint8Array): void {
		this.#connStats.bytesReceived += chunk.byteLength;
		this.#connStats.datagramsIn += 1;
	}

	/** @internal */
	_recordIncomingStreamBytes(bytes: number): void {
		this.#connStats.bytesReceived += bytes;
	}
}
