export {
	DATAGRAM_MIRROR_MAX,
	type DatagramMirrorFailure,
	type DatagramMirrorResult,
	decodeMirrorResult,
	MIRROR_FAILURE_CODES,
	type NativeDatagramMirrorResult,
	sendDatagramMirrorChecked,
} from "./native/datagram-mirror-core.js";
/** @internal */
export { NO_FAILURES } from "./native/datagram-mirror-core.js";
export {
	type DatagramMirrorAdmission,
	decodeMirrorAdmission,
	decodeMirrorReports,
	MIRROR_REPORTS_RING_CAP,
	type MirrorReport,
	type NativeDatagramMirrorAdmission,
	type NativeMirrorReport,
	normalizeMirrorReportsMax,
	sendDatagramMirrorPacedChecked,
} from "./native/datagram-mirror-paced.js";
