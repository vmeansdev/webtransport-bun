/**
 * The pinned release claim registry (`docs/release-claims.json`) and the
 * per-claim proof validators it names.
 *
 * The registry fixes, for the 1.0 release, which claims exist, which surface
 * each belongs to, whether it blocks GA, and what positive proof a `passed`
 * evidence entry must carry. `docs/release-status.json` only records progress
 * against it: doc-truth refuses a status file whose claim set or `gaRequired`
 * flags differ from the registry, and verification reads the registry from
 * the candidate commit itself, so changing a gate is a code change that
 * invalidates the candidate.
 *
 * A validator accepts an entry only on positive proof in the producing tool's
 * own output format: the recorded outcome is a success, the counts that make
 * the gate meaningful are non-zero, and the commit is the candidate (either
 * recorded in the content, or, for tools whose output carries no commit,
 * through a GitHub Actions producer whose head SHA verification re-checks).
 * Anything else -- an unknown document, `{}`, a text-only bundle -- is refused.
 */
export {
	artifactGlob,
	jobArtifactTemplates,
	jobDisplayPattern,
	type ProducingRun,
	parseWorkflow,
	producerPolicyProblems,
	sha256Text,
	templatePattern,
	workflowPathOf,
} from "./release-evidence/claims/producer-policy.ts";
export {
	parseRegistry,
	registrySha256,
	validateRegistry,
} from "./release-evidence/claims/registry.ts";
export {
	CLAIM_REGISTRY_RELATIVE_PATH,
	type ClaimRegistry,
	LOCAL_PROOF_KINDS,
	type ProducerPolicy,
	type ProofContext,
	type ProofKind,
	type ProofMember,
	type ProofSpec,
	type RegisteredClaim,
} from "./release-evidence/claims/types.ts";
export { validateClaimProof } from "./release-evidence/claims/validate.ts";
