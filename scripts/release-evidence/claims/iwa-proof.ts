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
};

/** Mirrors validateEvidence in tools/interop/run-iwa.mjs, plus the commit. */
export function iwaProof(ctx: ProofContext): string[] {
	const docs = parsedJson(ctx.members).filter(
		(d) =>
			isObject(d.doc) &&
			(d.doc as Record<string, unknown>).executionIdentity !== undefined,
	);
	if (docs.length === 0)
		return ["no IWA proof document (run-iwa.mjs evidence.json)"];
	const problems: string[] = [];
	for (const { name, doc } of docs) {
		const e = doc as IwaEvidence;
		const fail = (message: string) => problems.push(`${name}: ${message}`);
		if (e.schemaVersion !== 1) fail("schemaVersion must be 1");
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
		if (
			typeof e.certificateRotation?.oldHash !== "string" ||
			e.certificateRotation.oldHash === e.certificateRotation?.newHash
		)
			fail("certificate hash did not rotate");
		if (e.certificateRotation?.payload !== "iwa-rotated-cert")
			fail("rotated certificate path did not exchange a payload");
		if (e.sourceCommit !== ctx.commit)
			fail("sourceCommit is not the candidate");
	}
	return problems;
}
