import {
	ASSET_NAME,
	FRAGMENT_ASSET_NAME,
	FRAGMENT_KIND,
	MANIFEST_SCHEMA_VERSION,
	RELEASE_TAG,
	REPOSITORY,
	SHA40,
	SHA256,
} from "./constants.ts";
import { exactKeys, isIsoTimestamp, isObject } from "./manifest-shape.ts";
import { tagMatchesVersion } from "./release-version.ts";
import { validateEntry } from "./validate-entry.ts";

export function validateManifest(value: unknown): string[] {
	const errors: string[] = [];
	if (!isObject(value)) return ["manifest: must be an object"];
	exactKeys(
		value,
		[
			"schemaVersion",
			"repository",
			"packageVersion",
			"candidate",
			"claimRegistrySha256",
			"promotion",
			"entries",
		],
		"manifest",
		errors,
	);
	if (value.schemaVersion !== MANIFEST_SCHEMA_VERSION)
		errors.push(
			`manifest.schemaVersion: must equal ${MANIFEST_SCHEMA_VERSION}`,
		);
	if (
		typeof value.repository !== "string" ||
		!REPOSITORY.test(value.repository)
	)
		errors.push("manifest.repository: must be owner/name");
	if (
		value.packageVersion !== null &&
		(typeof value.packageVersion !== "string" ||
			!/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(value.packageVersion))
	)
		errors.push("manifest.packageVersion: must be null or a semantic version");
	const candidate = value.candidate;
	if (!isObject(candidate)) {
		errors.push("manifest.candidate: must be an object");
	} else {
		exactKeys(candidate, ["commit", "tag"], "manifest.candidate", errors);
		if (
			candidate.commit !== null &&
			(typeof candidate.commit !== "string" || !SHA40.test(candidate.commit))
		)
			errors.push(
				"manifest.candidate.commit: must be null or a 40-character commit",
			);
		if (
			candidate.tag !== null &&
			(typeof candidate.tag !== "string" || !RELEASE_TAG.test(candidate.tag))
		)
			errors.push("manifest.candidate.tag: must be null or a vX.Y.Z[-pre] tag");
		if ((candidate.commit === null) !== (candidate.tag === null))
			errors.push("manifest.candidate: commit and tag are bound together");
		if ((candidate.commit === null) !== (value.packageVersion === null))
			errors.push(
				"manifest.packageVersion: set exactly when a candidate is bound",
			);
		if ((candidate.commit === null) !== (value.claimRegistrySha256 === null))
			errors.push(
				"manifest.claimRegistrySha256: set exactly when a candidate is bound",
			);
		if (
			typeof candidate.tag === "string" &&
			typeof value.packageVersion === "string" &&
			!tagMatchesVersion(candidate.tag, value.packageVersion)
		)
			errors.push(
				"manifest.candidate.tag: must be v<packageVersion> or a pre-release of it",
			);
		if (value.promotion !== null) {
			const promotion = value.promotion;
			if (!isObject(promotion))
				errors.push("manifest.promotion: must be null or an object");
			else {
				exactKeys(
					promotion,
					["tag", "tagCommit", "verifiedAt", "assets"],
					"manifest.promotion",
					errors,
				);
				if (promotion.tag !== candidate.tag)
					errors.push("manifest.promotion.tag: must be the candidate tag");
				if (promotion.tagCommit !== candidate.commit)
					errors.push(
						"manifest.promotion.tagCommit: must be the candidate commit",
					);
				if (!isIsoTimestamp(promotion.verifiedAt))
					errors.push(
						"manifest.promotion.verifiedAt: must be an ISO-8601 UTC timestamp",
					);
				if (!Array.isArray(promotion.assets) || promotion.assets.length === 0)
					errors.push(
						"manifest.promotion.assets: must list the verified assets",
					);
				else
					promotion.assets.forEach((asset, index) => {
						const at = `manifest.promotion.assets[${index}]`;
						if (!isObject(asset)) {
							errors.push(`${at}: must be an object`);
							return;
						}
						exactKeys(asset, ["name", "size", "sha256"], at, errors);
						if (
							typeof asset.name !== "string" ||
							!(
								ASSET_NAME.test(asset.name) ||
								FRAGMENT_ASSET_NAME.test(asset.name)
							)
						)
							errors.push(`${at}.name: not an evidence asset name`);
						if (
							!Number.isSafeInteger(asset.size) ||
							(asset.size as number) <= 0
						)
							errors.push(`${at}.size: must be a positive integer`);
						if (typeof asset.sha256 !== "string" || !SHA256.test(asset.sha256))
							errors.push(`${at}.sha256: must be lowercase hex sha256`);
					});
			}
		}
	}
	if (
		value.claimRegistrySha256 !== null &&
		(typeof value.claimRegistrySha256 !== "string" ||
			!SHA256.test(value.claimRegistrySha256))
	)
		errors.push("manifest.claimRegistrySha256: must be null or a sha256");
	if (!Array.isArray(value.entries)) {
		errors.push("manifest.entries: must be an array");
		return errors;
	}
	const ids = new Set<string>();
	value.entries.forEach((entry, index) => {
		const location = `manifest.entries[${index}]`;
		validateEntry(entry, location, errors);
		if (!isObject(entry)) return;
		if (typeof entry.id === "string") {
			if (ids.has(entry.id))
				errors.push(`${location}.id: duplicate ${entry.id}`);
			ids.add(entry.id);
		}
		if (isObject(candidate)) {
			if (candidate.commit === null)
				errors.push(`${location}: entries require a bound candidate`);
			else if (entry.commit !== candidate.commit)
				errors.push(
					`${location}.commit: differs from manifest.candidate.commit`,
				);
		}
	});
	return errors;
}

export function validateFragment(value: unknown): string[] {
	const errors: string[] = [];
	if (!isObject(value)) return ["fragment: must be an object"];
	exactKeys(
		value,
		["schemaVersion", "kind", "repository", "commit", "tag", "entries"],
		"fragment",
		errors,
	);
	if (value.schemaVersion !== MANIFEST_SCHEMA_VERSION)
		errors.push(
			`fragment.schemaVersion: must equal ${MANIFEST_SCHEMA_VERSION}`,
		);
	if (value.kind !== FRAGMENT_KIND)
		errors.push(`fragment.kind: must be ${FRAGMENT_KIND}`);
	if (
		typeof value.repository !== "string" ||
		!REPOSITORY.test(value.repository)
	)
		errors.push("fragment.repository: must be owner/name");
	if (typeof value.commit !== "string" || !SHA40.test(value.commit))
		errors.push("fragment.commit: must be a 40-character commit");
	if (
		value.tag !== null &&
		(typeof value.tag !== "string" || !RELEASE_TAG.test(value.tag))
	)
		errors.push("fragment.tag: must be null or a vX.Y.Z[-pre] tag");
	if (!Array.isArray(value.entries)) {
		errors.push("fragment.entries: must be an array");
		return errors;
	}
	value.entries.forEach((entry, index) => {
		validateEntry(entry, `fragment.entries[${index}]`, errors);
		if (isObject(entry) && entry.commit !== value.commit)
			errors.push(
				`fragment.entries[${index}].commit: differs from fragment.commit`,
			);
	});
	return errors;
}
