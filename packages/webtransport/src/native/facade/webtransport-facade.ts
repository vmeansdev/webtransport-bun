import { validateCloseInfo } from "../../shared/options/close-info.js";
import {
	E_SESSION_CLOSED,
	type WebTransportError,
} from "../../shared/errors.js";
import { type SendPolicy, SendScheduler } from "../../shared/send-scheduler.js";
import type {
	ErrorCode,
	WebTransportCloseInfo,
	WebTransportCongestionControl,
} from "../../shared/types.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import { connectNativeClient } from "../client/client-connect.js";
import { toCloseInfo, toWebTransportError } from "../error-helpers.js";
import type {
	ClientOptions,
	WebTransportClientOptions,
	WebTransportWrapOptions,
} from "../types/types-client-options.js";
import type { WebTransportConnectionStats } from "../types/types-metrics.js";
import type { ClientSession } from "../types/types-session.js";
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
import {
	type FacadeSettings,
	urlFacadeSettings,
	wrapFacadeSettings,
} from "./webtransport-facade-options.js";
import { FacadeTraffic } from "./webtransport-facade-traffic.js";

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
	#incomingBidiCache: ReadableStream<{
		readable: ReadableStream<Uint8Array>;
		writable: WritableStream<Uint8Array>;
	}> | null = null;
	#incomingUniCache: ReadableStream<ReadableStream<Uint8Array>> | null = null;
	readonly #sendScheduler = new SendScheduler();
	#nextSendGroupId = 1;
	readonly #traffic = new FacadeTraffic();
	readonly #settings: FacadeSettings;

	constructor(session: ClientSession, options?: WebTransportWrapOptions);
	// Last, so ConstructorParameters<typeof WebTransport> is the W3C one.
	constructor(url: string, options?: WebTransportClientOptions);
	constructor(
		urlOrSession: string | ClientSession,
		options?: WebTransportClientOptions | WebTransportWrapOptions,
	) {
		const settings: FacadeSettings & { connectOptions?: ClientOptions } =
			typeof urlOrSession === "string"
				? urlFacadeSettings(
						urlOrSession,
						options as WebTransportClientOptions | undefined,
					)
				: wrapFacadeSettings(urlOrSession, options);
		this.#settings = settings;
		if (typeof urlOrSession === "string") {
			this.#sessionPromise = connectNativeClient(
				urlOrSession,
				settings.connectOptions,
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
		return this.#settings.congestionControl;
	}

	createSendGroup(): WebTransportSendGroup {
		return WebTransportSendGroup._create(this, this.#nextSendGroupId++);
	}

	get datagrams(): WebTransportDatagramDuplexStream {
		this.#datagramsCache ??= createDatagramStreams(
			this,
			this.#settings.datagramsReadableType,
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
			onSent: (bytes) => this.#traffic.recordSent(policy.groupId, bytes),
			onReceived: (bytes) => this._recordIncomingStreamBytes(bytes),
			strictW3CErrors: this.#settings.strictW3CErrors,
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
			onSent: (bytes) => this.#traffic.recordSent(policy.groupId, bytes),
			strictW3CErrors: this.#settings.strictW3CErrors,
		});
	}

	async getStats(): Promise<WebTransportConnectionStats> {
		return buildTransportConnectionStats(
			this.#state,
			this.#sessionPromise,
			this.#traffic.connStats,
		);
	}

	close(info?: WebTransportCloseInfo): void {
		validateCloseInfo(info, this.#settings.strictW3CErrors, "closeCode");
		this.#drainingResolve();
		if (this.#state === "closed" || this.#state === "failed") return;
		if (info) this.#pendingCloseInfo = info;
		if (this.#state === "connecting" && this.#failConnecting) {
			this.#closedWhileConnecting = true;
			this.#failConnecting(
				createMappedError(
					E_SESSION_CLOSED as ErrorCode,
					"E_SESSION_CLOSED: close() was called before the session was established",
					this.#settings.strictW3CErrors,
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
		return s?._maxDatagramSize?.() ?? this.#settings.configuredMaxDatagramSize;
	}

	/** @internal */
	_getState(): WebTransportState {
		return this.#state;
	}

	/** @internal */
	_isStrictW3CErrors(): boolean {
		return this.#settings.strictW3CErrors;
	}

	/** @internal */
	_resolveSendPolicy(options?: FacadeStreamCreateOptions): SendPolicy {
		return resolveTransportSendPolicy(this, options);
	}

	/** @internal */
	_recordSendGroupBytes(groupId: number, bytes: number): void {
		this.#traffic.recordGroupBytes(groupId, bytes);
	}

	/** @internal */
	async _getSendGroupStats(groupId: number): Promise<{
		bytesSent?: number;
		bytesAcknowledged?: number;
	}> {
		return { bytesSent: this.#traffic.groupBytesSent(groupId) };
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
				throw toWebTransportError(err, this.#settings.strictW3CErrors);
			});
			this.#traffic.recordDatagramOut(policy.groupId, chunk.byteLength);
		});
	}

	/** @internal */
	_recordIncomingDatagram(chunk: Uint8Array): void {
		this.#traffic.recordIncomingDatagram(chunk.byteLength);
	}

	/** @internal */
	_recordIncomingStreamBytes(bytes: number): void {
		this.#traffic.recordIncomingStreamBytes(bytes);
	}
}
