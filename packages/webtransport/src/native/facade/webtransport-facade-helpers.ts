import {
	E_SESSION_CLOSED,
	type WebTransportError,
} from "../../shared/errors.js";
import type {
	FacadeReceiveStream,
	WebTransportSendStream,
} from "../../shared/facade-streams.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import {
	type SendPolicy,
	type SendScheduler,
	webIdlLongLong,
} from "../../shared/send-scheduler.js";
import type { ErrorCode, WebTransportCloseInfo } from "../../shared/types.js";
import {
	SUPPRESS_READY_REJECTION_WARN,
	toCloseInfo,
	toWebTransportError,
} from "../error-helpers.js";
import { sessionStreamOpenOptions } from "../streams/stream-open.js";
import type {
	QuicConnectionStats,
	WebTransportConnectionStats,
} from "../types/types-metrics.js";
import type { ClientSession } from "../types/types-session.js";
import {
	type WebTransportDatagramHost,
	WebTransportSendGroup,
	type WebTransportState,
} from "./w3c-datagrams.js";
import { nodeDuplexToWebBidi } from "./web-streams-node.js";
import { nodeWritableToWebWritable } from "./web-streams-node-writable.js";

export type FacadeStreamCreateOptions = {
	sendOrder?: number;
	sendGroup?: WebTransportSendGroup | null;
	waitUntilAvailable?: boolean;
};

/** @internal */
export type FacadeConnStats = {
	bytesSent: number;
	bytesReceived: number;
	datagramsOut: number;
	datagramsIn: number;
};

/** @internal */
export function wireConnectLifecycle(params: {
	sessionPromise: Promise<ClientSession>;
	getState: () => WebTransportState;
	setState: (state: WebTransportState) => void;
	setSession: (session: ClientSession) => void;
	getPendingCloseInfo: () => WebTransportCloseInfo | null;
	isClosedWhileConnecting: () => boolean;
	setFailConnecting: (fn: (err: WebTransportError) => void) => void;
}): {
	ready: Promise<void>;
	closed: Promise<WebTransportCloseInfo>;
} {
	let rejectClosed!: (err: unknown) => void;
	const ready = new Promise<void>((resolve, reject) => {
		params.setFailConnecting((err) => {
			params.setState("failed");
			reject(err);
			rejectClosed?.(err);
		});
		params.sessionPromise.then(
			(s) => {
				params.setSession(s);
				if (params.getState() === "failed") {
					const pending = params.getPendingCloseInfo();
					s.close({
						code: pending?.closeCode,
						reason: pending?.reason,
					});
					return;
				}
				params.setState("connected");
				resolve();
			},
			(err) => {
				if (params.isClosedWhileConnecting()) {
					if (!SUPPRESS_READY_REJECTION_WARN) {
						const msg = err instanceof Error ? err.message : String(err);
						console.warn(
							`[webtransport] connect failed after close() during connect: ${msg}`,
						);
					}
					return;
				}
				params.setState("failed");
				reject(err);
			},
		);
	});
	// Attach no-op handler so connect-failure rejection on ready does not
	// surface as unhandled when a consumer observes only closed.
	ready.catch(() => {});

	const closed = new Promise<WebTransportCloseInfo>((resolve, reject) => {
		rejectClosed = reject;
		params.sessionPromise.then(
			(s) =>
				s.closed.then((info) => {
					if (params.getState() !== "failed") params.setState("closed");
					resolve(toCloseInfo(info));
				}, reject),
			(err) => {
				if (params.getState() !== "failed") {
					params.setState("closed");
				}
				reject(err);
			},
		);
	});
	// Attach no-op handler so connect-failure rejection on closed does not
	// surface as unhandled when a consumer awaits only ready.
	closed.catch(() => {});

	return { ready, closed };
}

/** @internal */
export function resolveTransportSendPolicy(
	owner: WebTransportDatagramHost,
	options?: {
		sendOrder?: number;
		sendGroup?: WebTransportSendGroup | null;
		waitUntilAvailable?: boolean;
	},
): SendPolicy {
	const sendOrder = webIdlLongLong(options?.sendOrder);
	let groupId = 0;
	if (options?.sendGroup != null) {
		if (!(options.sendGroup instanceof WebTransportSendGroup)) {
			throw new DOMException(
				"sendGroup belongs to another transport",
				"InvalidStateError",
			);
		}
		if (options.sendGroup._getTransport() !== owner) {
			throw new DOMException(
				"sendGroup belongs to another transport",
				"InvalidStateError",
			);
		}
		groupId = options.sendGroup._getId();
	}
	return { groupId, sendOrder };
}

/** @internal */
export function ensureTransportOpenForStream(
	state: WebTransportState,
	strictW3CErrors: boolean,
): void {
	if (state === "draining" || state === "closed" || state === "failed") {
		throw createMappedError(
			E_SESSION_CLOSED as ErrorCode,
			E_SESSION_CLOSED,
			strictW3CErrors,
		);
	}
}

/** @internal */
export async function buildTransportConnectionStats(
	state: WebTransportState,
	sessionPromise: Promise<ClientSession>,
	connStats: FacadeConnStats,
): Promise<WebTransportConnectionStats> {
	if (state === "failed") {
		throw new DOMException("Transport has failed", "InvalidStateError");
	}
	const s = await sessionPromise.catch(() => {
		throw new DOMException("Transport has failed", "InvalidStateError");
	});
	const quic = (
		s as unknown as { _connectionStats?: () => QuicConnectionStats | null }
	)._connectionStats?.();
	return {
		datagrams: {
			droppedIncoming: quic?.datagramsDroppedIncoming ?? 0,
			expiredIncoming: 0,
			expiredOutgoing: 0,
			lostOutgoing: 0,
		},
		bytesSent: quic ? quic.bytesSent : connStats.bytesSent,
		bytesReceived: quic ? quic.bytesReceived : connStats.bytesReceived,
		packetsSent: quic ? quic.packetsSent : 0,
		packetsReceived: quic ? quic.packetsReceived : 0,
		smoothedRtt: quic ? quic.rttMs : undefined,
		packetsLost: quic ? quic.packetsLost : undefined,
		estimatedSendRate: null,
	};
}

/** @internal */
export function wireDrainingSignals(
	closed: Promise<WebTransportCloseInfo>,
	sessionPromise: Promise<ClientSession>,
	resolveDraining: () => void,
): void {
	closed.then(
		() => resolveDraining(),
		() => resolveDraining(),
	);
	sessionPromise.then(
		(s) => {
			s.draining.then(
				() => resolveDraining(),
				() => resolveDraining(),
			);
		},
		() => {},
	);
}

/** @internal */
export async function openFacadeBidiStream(params: {
	state: WebTransportState;
	sessionPromise: Promise<ClientSession>;
	scheduler: SendScheduler;
	policy: SendPolicy;
	options?: { waitUntilAvailable?: boolean };
	onSent: (bytes: number) => void;
	onReceived: (bytes: number) => void;
	strictW3CErrors: boolean;
}): Promise<{
	readable: FacadeReceiveStream;
	writable: WebTransportSendStream;
}> {
	ensureTransportOpenForStream(params.state, params.strictW3CErrors);
	const s = await params.sessionPromise;
	const duplex = await s
		.createBidirectionalStream(sessionStreamOpenOptions(params.options))
		.catch((err: unknown) => {
			throw toWebTransportError(err, params.strictW3CErrors);
		});
	return nodeDuplexToWebBidi(
		duplex,
		params.scheduler,
		params.policy,
		params.onSent,
		params.onReceived,
		params.strictW3CErrors,
	);
}

/** @internal */
export async function openFacadeUniStream(params: {
	state: WebTransportState;
	sessionPromise: Promise<ClientSession>;
	scheduler: SendScheduler;
	policy: SendPolicy;
	options?: { waitUntilAvailable?: boolean };
	onSent: (bytes: number) => void;
	strictW3CErrors: boolean;
}): Promise<WebTransportSendStream> {
	ensureTransportOpenForStream(params.state, params.strictW3CErrors);
	const s = await params.sessionPromise;
	const writable = await s
		.createUnidirectionalStream(sessionStreamOpenOptions(params.options))
		.catch((err: unknown) => {
			throw toWebTransportError(err, params.strictW3CErrors);
		});
	return nodeWritableToWebWritable(
		writable,
		params.scheduler,
		params.policy,
		params.onSent,
		params.strictW3CErrors,
	);
}
