import {
	type DatagramMirrorAdmission,
	sendDatagramMirrorPacedChecked,
} from "../datagram-mirror.js";
import { datagramReflectorRuleChecked } from "../datagram-reflector.js";
import { E_UNSUPPORTED_ARGUMENT, WebTransportError } from "../errors.js";
import { registerServerInternals } from "../server-internals.js";
import type {
	NativeLogEvent,
	NativeServerHandle,
	NativeServerSessionEvent,
} from "./addon-types.js";
import { SUPPRESS_LOG_CALLBACK_WARN } from "./error-helpers.js";
import type { LogEvent } from "./types-limits.js";
import type { WebTransportServer } from "./types-server.js";
import { pacerStatsForwards } from "./validate-limits.js";

/** @internal */
export function createServerLogHelpers(log?: (event: LogEvent) => void): {
	emitUserLog: (event: LogEvent) => void;
	logCallback: (events: NativeLogEvent[]) => void;
} {
	const emitUserLog = (event: LogEvent): void => {
		if (!log) return;
		try {
			log(event);
		} catch (err) {
			if (!SUPPRESS_LOG_CALLBACK_WARN) {
				const msg = err instanceof Error ? err.message : String(err);
				console.warn(`[webtransport] log callback failed: ${msg}`);
			}
		}
	};
	const logCallback = (logEvents: NativeLogEvent[]): void => {
		for (const le of logEvents) {
			emitUserLog({
				level: le.level ?? "info",
				msg: le.msg ?? "",
				sessionId: le.sessionId,
				peerIp: le.peerIp,
				peerPort: le.peerPort,
			});
		}
	};
	return { emitUserLog, logCallback };
}

/** @internal */
export function sendServerMirrorPaced(
	handle: NativeServerHandle,
	targets: readonly string[],
	payload: Uint8Array,
): DatagramMirrorAdmission {
	return sendDatagramMirrorPacedChecked(
		(ids, bytes) => {
			const paced = handle.sendDatagramMirrorPaced;
			if (typeof paced !== "function") {
				throw new WebTransportError(
					E_UNSUPPORTED_ARGUMENT,
					"E_UNSUPPORTED_ARGUMENT: this addon was built without the egress pacer, so sendDatagramMirrorPaced has nothing to schedule onto",
				);
			}
			const admission = paced.call(handle, ids, bytes);
			if (!admission.paced) {
				throw new WebTransportError(
					E_UNSUPPORTED_ARGUMENT,
					"E_UNSUPPORTED_ARGUMENT: sendDatagramMirrorPaced needs the egress pacer; pass createServer({ egressPacer: { pps } }) or set WEBTRANSPORT_PACER_PPS before creating the server",
				);
			}
			return admission;
		},
		targets,
		payload,
	);
}

/** @internal */
export function bindServerInternals(
	server: WebTransportServer,
	handle: NativeServerHandle,
	onSessionEvents: (events: NativeServerSessionEvent[]) => void,
	ownedSessionCount: () => number,
): void {
	registerServerInternals(server, {
		setDatagramReflector: (rule) =>
			datagramReflectorRuleChecked((native) => {
				const install = handle.setDatagramReflector;
				if (typeof install !== "function") {
					throw new WebTransportError(
						E_UNSUPPORTED_ARGUMENT,
						"E_UNSUPPORTED_ARGUMENT: this addon was built without the datagram reflector, so setDatagramReflector has nothing to install",
					);
				}
				install.call(handle, native as never);
			}, rule),
		serverReflectRingBypass: () => handle.serverReflectRingBypass(),
		serverWorkerThreads: () => handle.serverWorkerThreads(),
		serverRecvRuntime: () => handle.serverRecvRuntime(),
		serverAckCadence: () => handle.serverAckCadence(),
		serverUdpSendBufferBytes: () => handle.serverUdpSendBufferBytes(),
		serverUdpSendBatch: () => handle.serverUdpSendBatch(),
		serverDatagramDriver: () => handle.serverDatagramDriver(),
		serverUdpSendEagainMode: () => handle.serverUdpSendEagainMode(),
		...pacerStatsForwards(handle),
		...(typeof handle.__sendPathDiagnostics === "function"
			? {
					__sendPathDiagnostics: (phase?: string) =>
						handle.__sendPathDiagnostics!(phase),
				}
			: {}),
		metricsSnapshot: () => handle.metricsSnapshot(),
		deliverSessionEventsForTests: (events) =>
			onSessionEvents(events as NativeServerSessionEvent[]),
		ownedSessionCountForTests: ownedSessionCount,
	});
}
