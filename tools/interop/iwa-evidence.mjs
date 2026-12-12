import { Buffer } from "node:buffer";

/** @param {{ channel?: string, executablePath?: string }} launchOptions */
export function iwaBrowserEvidence({ channel, executablePath }) {
	return {
		browserChannel: executablePath
			? "custom-executable"
			: (channel ?? "playwright-chromium"),
		browserExecutable: executablePath ?? null,
	};
}

function fingerprintHex(value, version, field) {
	if (typeof value === "string") {
		if (version === 2 && /^[0-9a-f]{64}$/.test(value)) return value;
		if (version === 1 && value.length === 44) {
			const bytes = Buffer.from(value, "base64");
			// The decoder accepts noncanonical text. The v1 producer used padded base64.
			if (bytes.length === 32 && bytes.toString("base64") === value)
				return bytes.toString("hex");
		}
	}
	throw new Error(
		`certificateRotation.${field} must be a 32-byte SHA-256 fingerprint in ${version === 1 ? "base64" : "lowercase hex"}`,
	);
}

/** Compare the certificate digests by their bytes, including for v1 records. */
export function iwaRotationFingerprints(evidence) {
	const { schemaVersion, certificateRotation } = evidence;
	if (schemaVersion !== 1 && schemaVersion !== 2)
		throw new Error("IWA evidence schemaVersion must be 1 or 2");
	const oldHash = fingerprintHex(
		certificateRotation?.oldHash,
		schemaVersion,
		"oldHash",
	);
	const newHash = fingerprintHex(
		certificateRotation?.newHash,
		schemaVersion,
		"newHash",
	);
	if (oldHash === newHash) throw new Error("certificate hash did not rotate");
	return { oldHash, newHash };
}

/** The signed app uses base64 pins for WebTransport. Publish their exact bytes
 * in hex so a leading base64 slash can never look like an absolute host path. */
export function publishedIwaEvidence(pageEvidence) {
	return {
		...pageEvidence,
		schemaVersion: 2,
		certificateRotation: {
			...pageEvidence.certificateRotation,
			...iwaRotationFingerprints(pageEvidence),
		},
	};
}
