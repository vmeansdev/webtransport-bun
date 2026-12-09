import {
	type DatagramMirrorAdmission,
	sendDatagramMirrorPacedChecked,
} from "../datagrams/datagram-mirror.js";
import { datagramReflectorRuleChecked } from "../datagrams/datagram-reflector.js";
import {
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../../shared/errors.js";
import {
	registerServerInternals,
	type ServerInternals,
} from "./server-internals.js";
import { callUserLog } from "../../shared/user-log.js";
import type {
	NativeLogEvent,
	NativeServerHandle,
	NativeServerSessionEvent,
} from "../addon-types.js";
import type { LogEvent } from "../types/types-limits.js";
import type { WebTransportServer } from "../types/types-server.js";
import { nativeLogForwarder } from "../user-log.js";

/**
 * Forward the pacer's diagnostic accessors, or forward nothing.
 *
 * The facade closes over the native handle, so without these the pacer's own
 * counters are unreachable from bench code. Pure accessors — they cannot
 * influence pacing or any measured path.
 *
 * The absence is the point. A current addon answers `"{}"` when the pacer knob
 * is off, so a forward that substituted `"{}"` for a method the addon does not
 * have would make a stale addon read as a deliberate unpaced run: a paced bench
 * cell would then produce an artifact with no pacer stats and nothing saying
 * why. Callers that need the pacer must check `typeof
 * __TESTING__.serverInternals(server).__pacerStatsJson === "function"` and
 * refuse when it is not.
 *
 * @internal
 */
export function pacerStatsForwards(handle: {
	__pacerStatsSnapshot?(): number;
	__pacerStatsJson?(token?: number): string;
}): Pick<ServerInternals, "__pacerStatsSnapshot" | "__pacerStatsJson"> {
	const snapshot = handle.__pacerStatsSnapshot;
	const json = handle.__pacerStatsJson;
	return {
		...(typeof snapshot === "function"
			? { __pacerStatsSnapshot: () => snapshot.call(handle) }
			: {}),
		...(typeof json === "function"
			? { __pacerStatsJson: (token?: number) => json.call(handle, token) }
			: {}),
	};
}

/** @internal */
export function createServerLogHelpers(log?: (event: LogEvent) => void): {
	emitUserLog: (event: LogEvent) => void;
	logCallback: (events: NativeLogEvent[]) => void;
} {
	const emitUserLog = (event: LogEvent): void => {
		if (log) callUserLog(log, event);
	};
	const logCallback = nativeLogForwarder(emitUserLog);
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
