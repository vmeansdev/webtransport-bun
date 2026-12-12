// Native half of the portable server entrypoint.
//
// Loaded only through a dynamic import from `./portable.js` on the native
// branch, because the native root module it imports pulls in `node:stream` —
// which must never be pulled into a Chromium Isolated Web App bundle.

import {
	E_INVALID_ARGUMENT,
	E_TLS,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../shared/errors.js";
import {
	createServer as createNativeServer,
	type ServerSession,
} from "../index.js";
import type {
	PortableCreateServerOptions,
	PortableServer,
	PortableServerSession,
} from "../portable.js";
import { sessionWebStreams } from "../native/server/server-internals.js";
import { decodePem } from "../shared/options/server-tls-args.js";

/**
 * Adapt a native `ServerSession` to {@link PortableServerSession}.
 *
 * Only the two stream constructors differ: the root session resolves them to
 * Node `Duplex`/`Writable`, so the portable session opens them through the
 * session's internal W3C openers instead, the same resource its incoming
 * streams use. Everything else passes through untouched.
 */
function toPortableSession(session: ServerSession): PortableServerSession {
	const webStreams = sessionWebStreams(session);
	return {
		get id() {
			return session.id;
		},
		get peer() {
			return session.peer;
		},
		get ready() {
			return session.ready;
		},
		get closed() {
			return session.closed;
		},
		get incomingBidirectionalStreams() {
			return session.incomingBidirectionalStreams;
		},
		get incomingUnidirectionalStreams() {
			return session.incomingUnidirectionalStreams as ReadableStream<
				ReadableStream<Uint8Array>
			>;
		},
		close: (info) => session.close(info),
		drain: () => session.drain(),
		sendDatagram: (data) => session.sendDatagram(data),
		incomingDatagrams: () => session.incomingDatagrams(),
		// Field by field: native-only counters (streamsAbandoned) stay off the
		// portable surface.
		metricsSnapshot: () => {
			const m = session.metricsSnapshot();
			return {
				datagramsIn: m.datagramsIn,
				datagramsOut: m.datagramsOut,
				streamsActive: m.streamsActive,
				queuedBytes: m.queuedBytes,
				streamWriteWaitCount: m.streamWriteWaitCount,
				streamWriteTimeoutCount: m.streamWriteTimeoutCount,
				streamsIdle: m.streamsIdle,
			};
		},
		createBidirectionalStream: (options) =>
			webStreams.createBidirectionalStream(options),
		createUnidirectionalStream: (options) =>
			webStreams.createUnidirectionalStream(options),
	};
}

export async function createNativePortableServer(
	opts: PortableCreateServerOptions,
): Promise<PortableServer> {
	const certPem = decodePem(opts.tls.certPem);
	const keyPem = decodePem(opts.tls.keyPem);
	const hasPem = certPem.trim().length > 0 && keyPem.trim().length > 0;
	if (certPem.trim().length > 0 !== keyPem.trim().length > 0) {
		throw new WebTransportError(
			E_INVALID_ARGUMENT,
			"E_INVALID_ARGUMENT: portable createServer: tls.certPem and tls.keyPem must both be set or both omitted",
		);
	}
	// `createServer` already refused allowSelfSigned beside a PEM pair.
	if (opts.tls.allowSelfSigned) {
		throw new WebTransportError(
			E_UNSUPPORTED_ARGUMENT,
			"E_UNSUPPORTED_ARGUMENT: portable createServer: tls.allowSelfSigned is wasm-only — supply tls.certPem/keyPem on the native backend",
		);
	}
	// The root createServer serves a generated development certificate for
	// empty PEM; the portable contract never does, on either backend.
	if (!hasPem) {
		throw new WebTransportError(
			E_TLS,
			"E_TLS: portable createServer: tls.certPem and tls.keyPem are required on the native backend",
		);
	}

	const server = createNativeServer({
		...(opts.host != null ? { host: opts.host } : {}),
		port: opts.port,
		tls: { certPem, keyPem },
		limits: opts.limits,
		// Native events are { level, msg, ... }; the portable shape adds the
		// `type` every wasm event has. Native messages are free text, so the
		// kind is the generic "log".
		log: opts.log && ((event) => opts.log?.({ type: "log", ...event })),
		debug: opts.debug,
		onSession: (session) => opts.onSession(toPortableSession(session)),
	});

	return {
		backend: "native",
		address: server.address,
		close: () => server.close(),
	};
}
