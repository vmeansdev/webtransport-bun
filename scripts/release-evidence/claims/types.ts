import type { DeclaredFile } from "../../release-evidence-content.ts";
import type { Producer } from "../lib/types.ts";

export const CLAIM_REGISTRY_RELATIVE_PATH = "docs/release-claims.json";

export type ProofSpec = ProofKind & {
	/** The files a bundle for this proof may contain, each with its content
	 * schema (scripts/release-evidence-content.ts). Anything else is refused. */
	files: DeclaredFile[];
};

/** Proof kinds a local (operator-run) producer may carry: human records
 * (a review verdict, a freeze confirmation). Everything else is tool output
 * and must come from a registered GitHub Actions producer through `fetch`. */
export const LOCAL_PROOF_KINDS: ReadonlySet<string> = new Set([
	"review-record",
	"no-change-confirmation",
]);

/**
 * Where a machine-produced claim's evidence may come from. A run is accepted
 * only when its workflow file (by repository path, as the Actions API reports
 * it) is `workflow`, that file at the candidate commit hashes to
 * `workflowSha256` (the reviewed workflow; doc-truth keeps the hash current),
 * one of `jobs` ran in it and every run of those jobs succeeded, and the
 * artifact's name matches the `artifact` glob.
 */
export type ProducerPolicy = {
	workflow: string;
	workflowSha256: string;
	jobs: string[];
	artifact: string;
};

export type ProofKind =
	| {
			kind: "command-records";
			minRecords?: number;
			/** Each invocation must match a record's complete argument vector. */
			requiredCommands?: string[][];
			commandPatterns?: string[];
			platforms?: string[];
	  }
	| { kind: "playwright-report"; minExpected?: number }
	| { kind: "fault-matrix"; profiles: string[] }
	| { kind: "fuzz-release-smoke" }
	| { kind: "llvm-cov-floors" }
	| { kind: "distributed-scale"; minSessions: number }
	| { kind: "npm-publish-identity" }
	| { kind: "soak-aggregate"; hours: number }
	| { kind: "iwa-proof" }
	| { kind: "review-record" }
	| { kind: "no-change-confirmation" };

export type RegisteredClaim = {
	id: string;
	surface: "native" | "wasm" | "release";
	gaRequired: boolean;
	proof: ProofSpec;
	/** Required for every machine proof kind; absent for local kinds. */
	producers?: ProducerPolicy[];
};

export type ClaimRegistry = { schemaVersion: 1; claims: RegisteredClaim[] };

export type ProofMember = { name: string; data: Uint8Array };

export type ProofContext = {
	producer?: Producer;
	tag?: string | null;
	commit: string;
	producerKind: "github-actions" | "local";
	members: ProofMember[];
	/** Repository root holding the floor checker used by `llvm-cov-floors`. */
	root: string;
};
