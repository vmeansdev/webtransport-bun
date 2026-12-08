import { unsafeStringReason } from "../../../tools/interop/evidence-privacy.ts";
import { REPOSITORY, SHA40 } from "./constants.ts";

// ---------------------------------------------------------------------------
// Manifest contract (kept in step with docs/release-evidence-manifest.schema.json)

export function isObject(value: unknown): value is Record<string, unknown> {
	return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isIsoTimestamp(value: unknown): value is string {
	if (typeof value !== "string") return false;
	const parsed = Date.parse(value);
	return Number.isFinite(parsed) && new Date(parsed).toISOString() === value;
}

export function exactKeys(
	value: Record<string, unknown>,
	allowed: readonly string[],
	location: string,
	errors: string[],
): void {
	for (const key of Object.keys(value)) {
		if (!allowed.includes(key))
			errors.push(`${location}: unknown property ${key}`);
	}
	for (const key of allowed) {
		if (!(key in value)) errors.push(`${location}: missing property ${key}`);
	}
}

export function validateProducer(
	value: unknown,
	location: string,
	errors: string[],
) {
	if (!isObject(value)) {
		errors.push(`${location}: must be an object`);
		return;
	}
	if (value.kind === "github-actions") {
		exactKeys(
			value,
			[
				"kind",
				"repository",
				"workflow",
				"workflowPath",
				"runId",
				"runAttempt",
				"url",
				"headSha",
				"artifact",
			],
			location,
			errors,
		);
		if (
			typeof value.workflowPath !== "string" ||
			!/^\.github\/workflows\/[A-Za-z0-9._-]+\.ya?ml$/.test(value.workflowPath)
		)
			errors.push(
				`${location}.workflowPath: must be the run's .github/workflows/<file> path`,
			);
		const artifact = value.artifact;
		if (
			!isObject(artifact) ||
			!Number.isSafeInteger(artifact.id) ||
			(artifact.id as number) <= 0 ||
			typeof artifact.name !== "string" ||
			!/^[A-Za-z0-9._-]+$/.test(artifact.name) ||
			typeof artifact.digest !== "string" ||
			!/^sha256:[0-9a-f]{64}$/.test(artifact.digest) ||
			Object.keys(artifact).length !== 3
		)
			errors.push(
				`${location}.artifact: must be {id, name, digest: sha256:<hex>} of the run artifact`,
			);
		if (
			typeof value.repository !== "string" ||
			!REPOSITORY.test(value.repository)
		)
			errors.push(`${location}.repository: must be owner/name`);
		if (typeof value.workflow !== "string" || value.workflow.length === 0)
			errors.push(`${location}.workflow: must be a non-empty string`);
		if (!Number.isSafeInteger(value.runId) || (value.runId as number) <= 0)
			errors.push(`${location}.runId: must be a positive integer`);
		if (
			!Number.isSafeInteger(value.runAttempt) ||
			(value.runAttempt as number) <= 0
		)
			errors.push(`${location}.runAttempt: must be a positive integer`);
		const expectedUrl = `https://github.com/${value.repository}/actions/runs/${value.runId}`;
		if (
			value.url !== expectedUrl &&
			value.url !== `${expectedUrl}/attempts/${value.runAttempt}`
		)
			errors.push(`${location}.url: must be the run URL ${expectedUrl}`);
		if (typeof value.headSha !== "string" || !SHA40.test(value.headSha))
			errors.push(`${location}.headSha: must be a 40-character commit`);
		return;
	}
	if (value.kind === "local") {
		exactKeys(value, ["kind", "description"], location, errors);
		if (
			typeof value.description !== "string" ||
			value.description.trim().length === 0 ||
			value.description.length > 300
		)
			errors.push(`${location}.description: must be 1..300 characters`);
		else if (unsafeStringReason(value.description))
			errors.push(
				`${location}.description: ${unsafeStringReason(value.description)}`,
			);
		return;
	}
	errors.push(`${location}.kind: must be github-actions or local`);
}
