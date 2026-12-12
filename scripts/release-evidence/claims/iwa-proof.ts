import { posix } from "node:path";
import { iwaRotationFingerprints } from "../../../tools/interop/iwa-evidence.mjs";
import { isObject, parsedJson } from "./proof-helpers.ts";
import type { ProofContext } from "./types.ts";

/** The fields of run-iwa.mjs evidence the validator reads; all untrusted. */
type IwaEvidence = {
	schemaVersion?: unknown;
	status?: unknown;
	executionIdentity?: unknown;
	protocol?: unknown;
	crossOriginIsolated?: unknown;
	directSockets?: unknown;
	functional?: {
		datagram?: unknown;
		bidi?: unknown;
		uni?: unknown;
		resetCode?: unknown;
		stopSendingCode?: unknown;
		peerClose?: { code?: unknown };
	};
	reconnects?: unknown;
	certificateRotation?: {
		oldPinRejected?: unknown;
		oldHash?: unknown;
		newHash?: unknown;
		payload?: unknown;
	};
	sourceCommit?: unknown;
	browserChannel?: unknown;
	signedBundleSha256?: unknown;
};

const requiredBrowsers = [
	["evidence.json", "playwright-chromium"],
	["evidence-chrome-beta.json", "chrome-beta"],
] as const;

/** Both browser runs must exercise the same signed bundle at the candidate. */
export function iwaProof(ctx: ProofContext): string[] {
	const docs = parsedJson(ctx.members);
	if (docs.length !== requiredBrowsers.length)
		return [
			"expected exactly evidence.json and evidence-chrome-beta.json from the two IWA browser runs",
		];
	const problems: string[] = [];
	let signedBundle: string | undefined;
	for (const [file, channel] of requiredBrowsers) {
		const record = docs.find(({ name }) => posix.basename(name) === file);
		if (!record || !isObject(record.doc)) {
			problems.push(`missing ${file} for ${channel}`);
			continue;
		}
		const e = record.doc as IwaEvidence;
		const fail = (message: string) =>
			problems.push(`${record.name}: ${message}`);
		if (e.browserChannel !== channel) fail(`browserChannel must be ${channel}`);
		if (
			typeof e.signedBundleSha256 !== "string" ||
			!/^[a-f0-9]{64}$/.test(e.signedBundleSha256)
		)
			fail("missing or invalid signedBundleSha256");
		else if (
			signedBundle !== undefined &&
			signedBundle !== e.signedBundleSha256
		)
			fail("signedBundleSha256 differs between browser runs");
		else signedBundle = e.signedBundleSha256;
		if (e.status !== "passed") fail("status is not passed");
		if (e.executionIdentity !== "browser-iwa-direct-sockets")
			fail("wrong execution identity");
		if (e.protocol !== "isolated-app:") fail("page was not an installed IWA");
		if (e.crossOriginIsolated !== true) fail("IWA was not isolated");
		if (e.directSockets !== true) fail("Direct Sockets was not exercised");
		if (e.functional?.datagram !== "iwa-datagram") fail("datagram failed");
		if (e.functional?.bidi !== "iwa-bidi") fail("bidi failed");
		if (e.functional?.uni !== "iwa-uni") fail("uni failed");
		if (e.functional?.resetCode !== 37) fail("RESET_STREAM code failed");
		if (e.functional?.stopSendingCode !== 41) fail("STOP_SENDING code failed");
		if (e.functional?.peerClose?.code !== 4100) fail("peer close failed");
		const reconnects = Array.isArray(e.reconnects) ? e.reconnects : [];
		if (
			reconnects.length !== 8 ||
			reconnects.some(
				(r: { attempt?: unknown; payload?: unknown } | null, i: number) =>
					r?.attempt !== i + 1 || r?.payload !== `iwa-reconnect-${i + 1}`,
			)
		)
			fail("expected eight successful reconnects");
		if (e.certificateRotation?.oldPinRejected !== true)
			fail("stale certificate pin was not rejected");
		try {
			iwaRotationFingerprints(e);
		} catch (error) {
			fail(error instanceof Error ? error.message : String(error));
		}
		if (e.certificateRotation?.payload !== "iwa-rotated-cert")
			fail("rotated certificate path did not exchange a payload");
		if (e.sourceCommit !== ctx.commit)
			fail("sourceCommit is not the candidate");
	}
	return problems;
}
