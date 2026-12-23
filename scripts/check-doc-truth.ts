#!/usr/bin/env bun

import {
	checkClaims,
	checkSupport,
	checkSurfaces,
} from "./checks/doc-truth/claims-surfaces.ts";
import { checkDocCrossLinks } from "./checks/doc-truth/doc-links.ts";
import {
	checkClaimRegistry,
	checkEvidence,
} from "./checks/doc-truth/evidence-registry.ts";
import { checkHostedH7Contract } from "./checks/doc-truth/hosted-h7.ts";
import { rootOverride, SHA40 } from "./checks/doc-truth/inputs.ts";
import { checkNarrativeStatusTruth } from "./checks/doc-truth/narrative-truth.ts";
import { readStatus, report, violations } from "./checks/doc-truth/report.ts";
import {
	checkDatagramDeliveryPath,
	checkRuntimeContract,
} from "./checks/doc-truth/runtime-contract.ts";
import { checkServerWorkersDocs } from "./checks/doc-truth/server-workers-docs.ts";
import { STATUS_SCHEMA_VERSION } from "./release-evidence-lib.ts";

if (process.env.CHECK_DOC_TRUTH_ROOT && rootOverride === undefined) {
	console.error(
		"check-doc-truth: ignoring CHECK_DOC_TRUTH_ROOT (set CHECK_DOC_TRUTH_ROOT_UNSAFE_TEST_SEAM=1 to honor it in tests)",
	);
}

const status = readStatus();
if (status) {
	if (status.schemaVersion !== STATUS_SCHEMA_VERSION) {
		report(
			"release-status.schemaVersion",
			`must equal ${STATUS_SCHEMA_VERSION}`,
		);
	}
	if (
		status.candidate?.readiness !== "pending" &&
		status.candidate?.readiness !== "ready"
	) {
		report("release-status.candidate.readiness", "must be pending or ready");
	}
	if (
		status.candidate?.commit !== null &&
		!SHA40.test(status.candidate?.commit ?? "")
	) {
		report(
			"release-status.candidate.commit",
			"must be null or a 40-character commit",
		);
	}
	checkClaimRegistry(status);
	const evidence = checkEvidence(status);
	const claims = checkClaims(status, evidence);
	checkSurfaces(status, claims);
	checkSupport(status, evidence);
	if (status.candidate?.readiness === "ready") {
		if (!status.candidate.commit || !SHA40.test(status.candidate.commit)) {
			report(
				"release-status.candidate.readiness",
				"ready release must be bound to a 40-character commit",
			);
		}
		for (const claim of claims.values()) {
			const blocksGa = claim.gaRequired !== false;
			if (blocksGa && claim.status !== "passed") {
				report(
					"release-status.candidate.readiness",
					`ready release still has non-passing gaRequired claim ${claim.id}`,
				);
			}
		}
		const iwa = claims.get("iwa-direct-sockets");
		if (!iwa) {
			report(
				"release-status.candidate.readiness",
				"ready release requires the iwa-direct-sockets claim",
			);
		} else if (iwa.status !== "passed" || iwa.evidenceIds.length === 0) {
			report(
				"release-status.candidate.readiness",
				"ready release requires iwa-direct-sockets to be passed with commit-bound evidence (run-iwa.mjs / iwa.yml artifacts)",
			);
		} else {
			const bound = iwa.evidenceIds.some((id) => {
				const entry = evidence.get(id);
				return (
					entry?.status === "passed" &&
					entry.commit === status.candidate.commit &&
					entry.claimIds.includes("iwa-direct-sockets")
				);
			});
			if (!bound) {
				report(
					"release-status.candidate.readiness",
					"ready release requires iwa-direct-sockets evidence bound to the release commit",
				);
			}
		}
	}
}
checkRuntimeContract();
checkServerWorkersDocs();
checkDatagramDeliveryPath();
checkNarrativeStatusTruth();
checkHostedH7Contract();
checkDocCrossLinks();

if (violations.length > 0) {
	for (const violation of violations) {
		console.error(`${violation.location}: ${violation.message}`);
	}
	console.error(
		`documentation truth check failed (${violations.length} violation(s))`,
	);
	process.exit(1);
}

console.log("documentation truth check passed");
