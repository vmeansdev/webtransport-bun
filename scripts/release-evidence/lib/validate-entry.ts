import { isSafeMemberName } from "./bundle.ts";
import { ASSET_NAME, CLAIM_ID, ENTRY_ID, SHA40, SHA256 } from "./constants.ts";
import {
	exactKeys,
	isIsoTimestamp,
	isObject,
	validateProducer,
} from "./manifest-shape.ts";

export function validateEntry(
	value: unknown,
	location: string,
	errors: string[],
): void {
	if (!isObject(value)) {
		errors.push(`${location}: must be an object`);
		return;
	}
	exactKeys(
		value,
		[
			"id",
			"claimIds",
			"asset",
			"size",
			"sha256",
			"commit",
			"status",
			"producer",
			"createdAt",
			"files",
		],
		location,
		errors,
	);
	if (typeof value.id !== "string" || !ENTRY_ID.test(value.id))
		errors.push(`${location}.id: must match ${ENTRY_ID}`);
	if (
		!Array.isArray(value.claimIds) ||
		value.claimIds.length === 0 ||
		!value.claimIds.every(
			(id) => typeof id === "string" && CLAIM_ID.test(id),
		) ||
		new Set(value.claimIds).size !== value.claimIds.length
	)
		errors.push(
			`${location}.claimIds: must be a non-empty list of unique claim ids`,
		);
	if (typeof value.asset !== "string" || !ASSET_NAME.test(value.asset))
		errors.push(`${location}.asset: must match ${ASSET_NAME}`);
	else if (
		typeof value.id === "string" &&
		value.asset !== `evidence-${value.id}.json` &&
		value.asset !== `evidence-${value.id}.tar.gz`
	)
		errors.push(
			`${location}.asset: must be evidence-<id>.json or evidence-<id>.tar.gz`,
		);
	if (!Number.isSafeInteger(value.size) || (value.size as number) <= 0)
		errors.push(`${location}.size: must be a positive integer`);
	if (typeof value.sha256 !== "string" || !SHA256.test(value.sha256))
		errors.push(`${location}.sha256: must be lowercase hex sha256`);
	if (typeof value.commit !== "string" || !SHA40.test(value.commit))
		errors.push(`${location}.commit: must be a 40-character commit`);
	if (value.status !== "passed" && value.status !== "failed")
		errors.push(`${location}.status: must be passed or failed`);
	validateProducer(value.producer, `${location}.producer`, errors);
	if (
		isObject(value.producer) &&
		value.producer.kind === "github-actions" &&
		value.producer.headSha !== value.commit
	)
		errors.push(`${location}.producer.headSha: must equal the entry commit`);
	if (!isIsoTimestamp(value.createdAt))
		errors.push(`${location}.createdAt: must be an ISO-8601 UTC timestamp`);
	if (!Array.isArray(value.files) || value.files.length === 0) {
		errors.push(`${location}.files: must list at least one file`);
	} else {
		const names = new Set<string>();
		value.files.forEach((file, index) => {
			const fileLocation = `${location}.files[${index}]`;
			if (!isObject(file)) {
				errors.push(`${fileLocation}: must be an object`);
				return;
			}
			exactKeys(file, ["name", "size", "sha256"], fileLocation, errors);
			if (typeof file.name !== "string" || !isSafeMemberName(file.name))
				errors.push(`${fileLocation}.name: must be a safe relative name`);
			else if (names.has(file.name))
				errors.push(`${fileLocation}.name: duplicate`);
			else names.add(file.name);
			if (!Number.isSafeInteger(file.size) || (file.size as number) < 0)
				errors.push(`${fileLocation}.size: must be a non-negative integer`);
			if (typeof file.sha256 !== "string" || !SHA256.test(file.sha256))
				errors.push(`${fileLocation}.sha256: must be lowercase hex sha256`);
		});
		if (
			typeof value.asset === "string" &&
			value.asset.endsWith(".json") &&
			value.files.length !== 1
		)
			errors.push(
				`${location}.files: a single-file asset lists exactly one file`,
			);
	}
}
