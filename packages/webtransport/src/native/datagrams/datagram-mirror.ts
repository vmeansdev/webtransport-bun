export {
	DATAGRAM_MIRROR_MAX,
	type DatagramMirrorFailure,
	type DatagramMirrorResult,
	decodeMirrorResult,
	MIRROR_FAILURE_CODES,
	type NativeDatagramMirrorResult,
	sendDatagramMirrorChecked,
} from "./datagram-mirror-core.js";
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
} from "./datagram-mirror-paced.js";
