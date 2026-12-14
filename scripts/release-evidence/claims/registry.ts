import { createHash } from "node:crypto";
import { CONTENT_SCHEMA_NAMES } from "../../release-evidence-content.ts";

import { isObject } from "./proof-helpers.ts";
import { type ClaimRegistry, LOCAL_PROOF_KINDS } from "./types.ts";

const PROOF_KINDS = new Set([
	"command-records",
	"playwright-report",
	"fault-matrix",
	"fuzz-release-smoke",
	"llvm-cov-floors",
	"distributed-scale",
	"npm-publish-identity",
	"soak-aggregate",
	"iwa-proof",
	"review-record",
	"no-change-confirmation",
]);

export function registrySha256(text: string): string {
	return createHash("sha256").update(text).digest("hex");
}

export function validateRegistry(value: unknown): string[] {
	const errors: string[] = [];
	if (!isObject(value)) return ["claim registry: must be an object"];
	if (value.schemaVersion !== 1)
		errors.push("claim registry: schemaVersion must be 1");
	if (!Array.isArray(value.claims) || value.claims.length === 0) {
		errors.push("claim registry: claims must be a non-empty array");
		return errors;
	}
	const ids = new Set<string>();
	value.claims.forEach((claim, index) => {
		const at = `claim registry claims[${index}]`;
		if (!isObject(claim)) {
			errors.push(`${at}: must be an object`);
			return;
		}
		const keys = Object.keys(claim)
			.filter((key) => key !== "producers")
			.sort()
			.join(",");
		if (keys !== "gaRequired,id,proof,surface")
			errors.push(
				`${at}: must have exactly id, surface, gaRequired, proof (and producers)`,
			);
		if (isObject(claim.proof) && typeof claim.proof.kind === "string") {
			const local = LOCAL_PROOF_KINDS.has(claim.proof.kind);
			if (local && claim.producers !== undefined)
				errors.push(
					`${at}.producers: a ${claim.proof.kind} record is human work and has no CI producer`,
				);
			if (!local)
				errors.push(
					...producerPolicyErrors(claim.producers, `${at}.producers`),
				);
		}
		if (typeof claim.id !== "string" || !/^[a-z0-9][a-z0-9-]*$/.test(claim.id))
			errors.push(`${at}.id: invalid`);
		else if (ids.has(claim.id)) errors.push(`${at}.id: duplicate ${claim.id}`);
		else ids.add(claim.id);
		if (!["native", "wasm", "release"].includes(claim.surface as string))
			errors.push(`${at}.surface: must be native, wasm or release`);
		if (typeof claim.gaRequired !== "boolean")
			errors.push(`${at}.gaRequired: must be a boolean`);
		if (!isObject(claim.proof) || !PROOF_KINDS.has(claim.proof.kind as string))
			errors.push(`${at}.proof: unknown proof kind`);
		else {
			const commands = claim.proof.requiredCommands;
			if (
				commands !== undefined &&
				(claim.proof.kind !== "command-records" ||
					!Array.isArray(commands) ||
					commands.length === 0 ||
					!commands.every(
						(argv) =>
							Array.isArray(argv) &&
							argv.length > 0 &&
							argv.every((arg) => typeof arg === "string" && arg.length > 0),
					))
			)
				errors.push(
					`${at}.proof.requiredCommands: must declare nonempty command argument vectors for command-records`,
				);
			const profiles = claim.proof.profiles;
			if (
				claim.proof.kind === "fault-matrix" &&
				(!Array.isArray(profiles) ||
					profiles.length === 0 ||
					!profiles.every((p) => typeof p === "string" && p.length > 0))
			)
				errors.push(`${at}.proof.profiles: must list the fault profiles`);
			const files = claim.proof.files;
			if (!Array.isArray(files) || files.length === 0)
				errors.push(
					`${at}.proof.files: must declare the files a bundle may contain`,
				);
			else
				files.forEach((file, fileIndex) => {
					if (
						!isObject(file) ||
						Object.keys(file).sort().join(",") !== "match,schema" ||
						typeof file.match !== "string" ||
						!/^[A-Za-z0-9._*/-]+$/.test(file.match) ||
						typeof file.schema !== "string" ||
						!CONTENT_SCHEMA_NAMES.has(file.schema)
					)
						errors.push(
							`${at}.proof.files[${fileIndex}]: must be {match: <glob>, schema: <known content schema>}`,
						);
				});
		}
	});
	return errors;
}

const WORKFLOW_PATH = /^\.github\/workflows\/[A-Za-z0-9._-]+\.ya?ml$/;

function producerPolicyErrors(value: unknown, at: string): string[] {
	if (!Array.isArray(value) || value.length === 0)
		return [
			`${at}: a machine-produced claim must name its CI producer(s) (workflow, workflowSha256, jobs, artifact)`,
		];
	const errors: string[] = [];
	value.forEach((policy, index) => {
		const where = `${at}[${index}]`;
		if (
			!isObject(policy) ||
			Object.keys(policy).sort().join(",") !==
				"artifact,jobs,workflow,workflowSha256"
		) {
			errors.push(
				`${where}: must be exactly {workflow, workflowSha256, jobs, artifact}`,
			);
			return;
		}
		if (
			typeof policy.workflow !== "string" ||
			!WORKFLOW_PATH.test(policy.workflow)
		)
			errors.push(`${where}.workflow: must be a .github/workflows/<file> path`);
		if (
			typeof policy.workflowSha256 !== "string" ||
			!/^[0-9a-f]{64}$/.test(policy.workflowSha256)
		)
			errors.push(`${where}.workflowSha256: must be a sha256 hex digest`);
		if (
			!Array.isArray(policy.jobs) ||
			policy.jobs.length === 0 ||
			!policy.jobs.every(
				(job) => typeof job === "string" && /^[A-Za-z0-9_-]+$/.test(job),
			)
		)
			errors.push(`${where}.jobs: must list workflow job ids`);
		if (
			typeof policy.artifact !== "string" ||
			!/^[A-Za-z0-9._*-]+$/.test(policy.artifact)
		)
			errors.push(`${where}.artifact: must be an artifact name glob`);
	});
	return errors;
}

export function parseRegistry(text: string): ClaimRegistry {
	const value = JSON.parse(text) as unknown;
	const errors = validateRegistry(value);
	if (errors.length > 0)
		throw new Error(`invalid claim registry:\n - ${errors.join("\n - ")}`);
	return value as ClaimRegistry;
}
