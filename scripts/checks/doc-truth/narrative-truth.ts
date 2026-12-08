import { relative } from "node:path";
import {
	CI_PATH,
	COMPATIBILITY_PATH,
	FAQ_PATH,
	HISTORICAL_HARDENING_PLAN_PATH,
	PACKAGE_README_PATH,
	RELEASE_CHECKLIST_PATH,
	ROOT,
	ROOT_README_PATH,
} from "./inputs.ts";
import { readText, report } from "./report.ts";

export const STALE_PACKAGE_README_PHRASES = [
	"@canary",
	"no 1.0 release candidate",
	"../../docs/",
	"not a stable/GA promise",
	"candidate targets, not current support claims",
] as const;

export function checkNarrativeStatusTruth(): void {
	const faq = readText(FAQ_PATH);
	if (faq !== undefined) {
		if (/zero known P[0-4]/i.test(faq)) {
			report(
				relative(ROOT, FAQ_PATH),
				"must not claim zero known P-level findings outside the commit-bound review manifest",
			);
		}
		if (!faq.includes("docs/release-status.json")) {
			report(
				relative(ROOT, FAQ_PATH),
				"production-readiness answer must defer to docs/release-status.json",
			);
		}
	}

	const historicalPlan = readText(HISTORICAL_HARDENING_PLAN_PATH);
	if (historicalPlan !== undefined) {
		if (!historicalPlan.includes("Historical plan (superseded)")) {
			report(
				relative(ROOT, HISTORICAL_HARDENING_PLAN_PATH),
				"superseded native-only plan must carry an explicit historical banner",
			);
		}
		if (!historicalPlan.includes("docs/release-status.json")) {
			report(
				relative(ROOT, HISTORICAL_HARDENING_PLAN_PATH),
				"superseded plan must point to the canonical current status",
			);
		}
	}

	const compatibility = readText(COMPATIBILITY_PATH);
	if (compatibility !== undefined) {
		if (!compatibility.includes("configured 1.0 release targets")) {
			report(
				relative(ROOT, COMPATIBILITY_PATH),
				"compatibility matrices must identify themselves as configured release targets",
			);
		}
		if (!compatibility.includes("docs/release-status.json")) {
			report(
				relative(ROOT, COMPATIBILITY_PATH),
				"compatibility policy must defer support claims to docs/release-status.json",
			);
		}
	}

	for (const path of [CI_PATH, RELEASE_CHECKLIST_PATH]) {
		const releaseDocs = readText(path);
		if (releaseDocs === undefined) continue;
		for (const requiredGate of ["fuzz", "package-consumers"]) {
			if (!releaseDocs.includes(requiredGate)) {
				report(
					relative(ROOT, path),
					`must name the release-blocking ${requiredGate} gate`,
				);
			}
		}
	}

	const rootReadme = readText(ROOT_README_PATH);
	if (rootReadme !== undefined) {
		const location = relative(ROOT, ROOT_README_PATH);
		if (!rootReadme.includes("docs/release-status.json")) {
			report(
				location,
				"release-truth wording must defer support/readiness to docs/release-status.json",
			);
		}
		for (const phrase of [
			"candidate surfaces, not stable/GA",
			"Candidate support remains unclaimed",
			"Readiness remains pending",
		]) {
			if (!rootReadme.includes(phrase)) {
				report(location, `must include the release-truth phrase: ${phrase}`);
			}
		}
	}

	// The package README ships inside the npm tarball, so it must read the same
	// for a release candidate and for 1.0.0. Status lives on the release status
	// page, not in the tarball.
	const packageReadme = readText(PACKAGE_README_PATH);
	if (packageReadme !== undefined) {
		const lowered = packageReadme.toLowerCase();
		for (const stale of STALE_PACKAGE_README_PHRASES) {
			if (lowered.includes(stale.toLowerCase())) {
				report(
					relative(ROOT, PACKAGE_README_PATH),
					`must not contain release-status wording that goes stale in a published tarball: ${stale}`,
				);
			}
		}
	}
}
