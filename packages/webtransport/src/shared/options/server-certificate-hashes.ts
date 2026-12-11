import { E_INVALID_ARGUMENT, E_UNSUPPORTED_ARGUMENT } from "../errors.js";
import { assertOptionsContainer } from "./options.js";
import { createW3CMappedError } from "./w3c-client-options.js";

/** The keys of one `serverCertificateHashes` entry. @internal */
export const SERVER_CERTIFICATE_HASH_KEYS = ["algorithm", "value"] as const;

/**
 * The entries of a `serverCertificateHashes` array `validateW3CClientOptions`
 * has already accepted as a non-empty array: each must be a 32-byte SHA-256
 * digest. Both engines pin with these checks.
 *
 * @internal
 */
export function validateServerCertificateHashEntries(
	arr: ReadonlyArray<{ algorithm: string; value: unknown }>,
	strictW3CErrors?: boolean,
): void {
	arr.forEach((entry, i) => {
		assertOptionsContainer(
			entry,
			`serverCertificateHashes[${i}]`,
			strictW3CErrors,
		);
		if (entry.algorithm !== "sha-256") {
			throw createW3CMappedError(
				E_UNSUPPORTED_ARGUMENT,
				`E_UNSUPPORTED_ARGUMENT: serverCertificateHashes only supports algorithm "sha-256", got "${entry.algorithm}"`,
				strictW3CErrors,
			);
		}
		if (
			!(entry.value instanceof ArrayBuffer) &&
			!ArrayBuffer.isView(entry.value)
		) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				"E_INVALID_ARGUMENT: serverCertificateHashes entry value must be BufferSource",
				strictW3CErrors,
			);
		}
		if (entry.value.byteLength !== 32) {
			throw createW3CMappedError(
				E_INVALID_ARGUMENT,
				`E_INVALID_ARGUMENT: serverCertificateHashes sha-256 value must be exactly 32 bytes, got ${entry.value.byteLength}`,
				strictW3CErrors,
			);
		}
	});
}
