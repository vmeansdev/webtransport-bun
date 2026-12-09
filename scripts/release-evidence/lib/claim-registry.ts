import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
	CLAIM_REGISTRY_RELATIVE_PATH,
	type ClaimRegistry,
	parseRegistry,
	registrySha256,
} from "../../release-claims.ts";
import { runGit } from "./gh-git.ts";

// ---------------------------------------------------------------------------
// Claim registry

export function registryPath(root: string): string {
	return join(root, CLAIM_REGISTRY_RELATIVE_PATH);
}

/** The registry text committed at `commit`; the gate set is whatever the
 * candidate itself pinned, never what a later checkout says. */
export function registryTextAt(root: string, commit: string): string {
	const result = runGit(
		["show", `${commit}:${CLAIM_REGISTRY_RELATIVE_PATH}`],
		root,
	);
	if (result.status !== 0)
		throw new Error(
			`candidate ${commit} has no ${CLAIM_REGISTRY_RELATIVE_PATH}; it predates the pinned claim registry`,
		);
	return result.stdout;
}

/** Registry for packaging: the working tree's, which must be the one the
 * manifest bound (when it bound one). */
export function loadWorkingRegistry(
	root: string,
	expectedSha256: string | null,
): ClaimRegistry {
	const text = readFileSync(registryPath(root), "utf8");
	if (expectedSha256 !== null && registrySha256(text) !== expectedSha256)
		throw new Error(
			`${CLAIM_REGISTRY_RELATIVE_PATH} differs from the registry bound to the candidate`,
		);
	return parseRegistry(text);
}
