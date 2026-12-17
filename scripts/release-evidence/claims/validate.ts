import { contentProblems } from "../../release-evidence-content.ts";
import { commandRecords, playwrightReport } from "./command-proofs.ts";
import { faultMatrix } from "./fault-proof.ts";
import { noChangeConfirmation, reviewRecord } from "./human-records.ts";
import { iwaProof } from "./iwa-proof.ts";
import { requireProvenance } from "./proof-helpers.ts";
import {
	distributedScale,
	fuzzReleaseSmoke,
	llvmCovFloors,
	npmPublishIdentity,
	soakAggregate,
} from "./tool-output-proofs.ts";
import {
	LOCAL_PROOF_KINDS,
	type ProofContext,
	type RegisteredClaim,
} from "./types.ts";

/** Positive-proof check of one passed entry for one registered claim. */
export function validateClaimProof(
	claim: RegisteredClaim,
	ctx: ProofContext,
): string[] {
	const spec = claim.proof;
	// Content is allowlisted before any outcome is read: undeclared files,
	// unknown fields and untyped values are refused outright.
	const content = contentProblems(ctx.members, spec.files);
	if (content.length > 0) return content;
	// Tool output is only evidence when an Actions run produced it.
	if (!LOCAL_PROOF_KINDS.has(spec.kind)) {
		const provenance = requireProvenance(ctx, spec.kind);
		if (provenance.length > 0) return provenance;
	}
	switch (spec.kind) {
		case "command-records":
			return commandRecords(ctx, spec, claim.id);
		case "playwright-report":
			return playwrightReport(ctx, spec, claim.id);
		case "fault-matrix":
			return faultMatrix(ctx, spec);
		case "fuzz-release-smoke":
			return fuzzReleaseSmoke(ctx);
		case "llvm-cov-floors":
			return llvmCovFloors(ctx);
		case "distributed-scale":
			return distributedScale(ctx, spec);
		case "npm-publish-identity":
			return npmPublishIdentity(ctx);
		case "soak-aggregate":
			return soakAggregate(ctx, spec);
		case "iwa-proof":
			return iwaProof(ctx);
		case "review-record":
			return reviewRecord(ctx);
		case "no-change-confirmation":
			return noChangeConfirmation(ctx);
	}
}
