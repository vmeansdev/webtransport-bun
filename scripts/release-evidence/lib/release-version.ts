/** Base version without its pre-release suffix: 1.0.0-rc.2 -> 1.0.0. */
export function baseVersion(version: string): string {
	return version.replace(/-.*$/, "");
}

/**
 * The candidate tag names the package version at the candidate commit,
 * either exactly (`v1.0.0-rc.2` for package 1.0.0-rc.2) or as a pre-release
 * of a stable package version (`v1.0.0-rc.2` for package 1.0.0, so the GA tag
 * `v1.0.0` can later point at the same commit).
 */
export function tagMatchesVersion(tag: string, version: string): boolean {
	if (!/^\d+\.\d+\.\d+$/.test(version)) return false;
	return (
		tag === `v${version}` ||
		new RegExp(
			`^v${version.replaceAll(".", "\\.")}-[0-9A-Za-z][0-9A-Za-z.-]*$`,
		).test(tag)
	);
}
