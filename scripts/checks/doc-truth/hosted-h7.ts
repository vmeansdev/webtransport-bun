import { relative } from "node:path";
import {
	CI_PATH,
	LOAD_README_PATH,
	RELEASE_CHECKLIST_PATH,
	ROOT,
} from "./inputs.ts";
import { readText, report } from "./report.ts";

/**
 * The hosted H7 closure lane is a preregistered dispatch: every value below is
 * enforced somewhere in `.github/workflows/soak-long.yml`,
 * `scripts/validate-soak-inputs.sh`, or `verify-h7-hosted` in
 * `tools/load/soak-addon.ts`. Operator docs that disagree with these send a
 * dispatch the validator rejects, or worse, one it accepts for the wrong
 * workload, so all three carry the identical contract.
 */
export const H7_REQUIRED_TEXT = [
	"H7 hosted closure lane",
	"soak-long-<campaign_seed>",
	"at least 5 CPUs and 8 GiB",
	"fails closed rather than downscaling",
	"refs/tags/h7-batch-delivery-<candidate-sha>",
	"verify-h7-hosted",
	"does not replace the 24h/72h release soak",
] as const;
// Reserve explicit assignments for actual dispatch instructions. The checklist
// also describes ordinary hosted soaks, so scope segment counts to the H7 lane.
export const H7_PINNED_VALUES = [
	["duration_hours", "2"],
	["runner_type", "self-hosted"],
	["runner_mode", "dedicated"],
	["segment_index", "1"],
	["segment_count", "1"],
	["datagram_batch", "64"],
	["rss_ceiling_mb", "1750"],
	["committed_abort_mb", "2200"],
	["heap_debug", "0"],
	["runner_profile", "h7-fixed-large"],
	["sessions", "500"],
	["datagrams_per_sec", "500"],
	["streams_per_sec", "5"],
] as const;

function dispatchText(doc: string): string {
	// Preserve values from the operator checklist's compact Markdown table.
	return doc
		.replace(/^\| `(heap_debug|committed_abort_mb)` \| (\S+) \|$/gm, "$1=$2")
		.replace(
			/^\| `segment_index` \/ `segment_count` \| (\S+) of (\S+) \|$/gm,
			"segment_index=$1 $2",
		);
}

function assignments(text: string, parameter: string): Set<string> {
	const pattern = new RegExp(
		`(?<![\\w-])${parameter}\\s*=\\s*([\\w+-]+(?:\\.[\\w+-]+)*)`,
		"g",
	);
	return new Set(Array.from(text.matchAll(pattern), (match) => match[1] ?? ""));
}

/** Mode lists written before the 2-hour lane existed. */
export const STALE_SOAK_MODE_LISTS = [
	"1h/24h/72h",
	"1h, 24h, 72h",
	"1h, 24h, or 72h",
] as const;
/** Self-hosted segmentation the workflow refuses; only `segment_count=1` runs. */
export const STALE_SELF_HOSTED_SEGMENTATION = [
	"segment_count=4",
	"segment_count=12",
	"4x6h",
	"12x6h",
] as const;
export const LOCAL_DIAGNOSTIC_MARKERS = [
	"soak.ts",
	"30-minute",
	"30 minutes",
	"nightly",
] as const;
export const HOSTED_EVIDENCE_WORDS = [
	"H7",
	"release evidence",
	"soak-long evidence",
] as const;

/**
 * The three operator-facing soak contracts have to agree on the hosted H7 lane
 * exactly, and none of them may present it as a substitute for the release
 * soak policy it supplements.
 */
export function checkHostedH7Contract(): void {
	for (const path of [CI_PATH, RELEASE_CHECKLIST_PATH, LOAD_README_PATH]) {
		const doc = readText(path);
		if (doc === undefined) continue;
		const location = relative(ROOT, path);
		const text = dispatchText(doc);
		const lane =
			text.split(/^#+ H7 hosted closure lane\s*$/m)[1]?.split(/^#+ /m)[0] ?? "";
		for (const required of H7_REQUIRED_TEXT) {
			if (!doc.includes(required)) {
				report(
					location,
					`H7 hosted closure lane contract is missing required text: ${required}`,
				);
			}
		}
		if (/\breplaces the 24h\/72h release soak\b/i.test(doc)) {
			report(
				location,
				"H7 must not be offered as a replacement for the release soak",
			);
		}
		for (const [parameter, pinned] of H7_PINNED_VALUES) {
			const values = assignments(
				parameter === "segment_count" ? lane : text,
				parameter,
			);
			if (!values.has(pinned) || !text.includes(`${parameter}=${pinned}`)) {
				report(
					location,
					`H7 hosted closure lane contract is missing required text: ${parameter}=${pinned}`,
				);
			}
			for (const found of values) {
				if (found === pinned) continue;
				// The rule is deliberately blunt, so the message has to carry the
				// way out. Someone describing another lane or a past configuration
				// trips this honestly, and without a stated remedy the tempting fix
				// is to weaken the rule that closes the contradiction bypass.
				report(
					location,
					`contradicts the pinned H7 dispatch value ${parameter}=${pinned}: found ${parameter}=${found}. ` +
						`If that value belongs to a different lane or to a past configuration, write it in prose ` +
						`("8 datagrams per batch", "a 900 MB ceiling") instead: the ${parameter}=<value> form is ` +
						`reserved for the pinned H7 dispatch values, so do not relax this rule to make room for it.`,
				);
			}
		}
		if (path === RELEASE_CHECKLIST_PATH) continue;
		for (const stale of STALE_SOAK_MODE_LISTS) {
			if (doc.includes(stale)) {
				report(
					location,
					`soak-long mode list "${stale}" omits the 2-hour H7 hosted closure lane`,
				);
			}
		}
	}

	const checklist = readText(RELEASE_CHECKLIST_PATH);
	if (checklist !== undefined) {
		const location = relative(ROOT, RELEASE_CHECKLIST_PATH);
		for (const stale of STALE_SELF_HOSTED_SEGMENTATION) {
			if (checklist.includes(stale)) {
				report(
					location,
					`contradicts the workflow-enforced self-hosted segmentation: "${stale}"`,
				);
			}
		}
		// Matched against collapsed lowercase text so the required sentence may
		// wrap or start a sentence in prose.
		const normalized = checklist.toLowerCase().replaceAll(/\s+/g, " ");
		if (
			!/self-hosted 24h and 72h campaigns use segment_count=1(?![\w-]|\.\d)/.test(
				normalized,
			)
		) {
			report(
				location,
				"must state that self-hosted 24h and 72h campaigns use segment_count=1",
			);
		}
		for (const hosted of ["segment_count=5", "segment_count=15"]) {
			if (
				!assignments(checklist, "segment_count").has(
					hosted.slice("segment_count=".length),
				)
			) {
				report(
					location,
					`must retain the GitHub-hosted segmentation value ${hosted}`,
				);
			}
		}
		const plain = checklist.replaceAll("`", "").replace(/\s+/g, " ");
		for (const [hours, count] of [
			[24, 5],
			[72, 15],
		] as const) {
			const pair = `segment_count=${count} for ${hours}h`;
			if (!new RegExp(`\\b${pair}\\b`).test(plain))
				report(location, `must associate GitHub-hosted ${pair}`);
		}
	}

	const loadReadme = readText(LOAD_README_PATH);
	if (loadReadme !== undefined) {
		const location = relative(ROOT, LOAD_README_PATH);
		if (!loadReadme.includes("legacy local diagnostic")) {
			report(
				location,
				"must label the 30-minute soak.ts path a legacy local diagnostic",
			);
		}
		const sentences = loadReadme
			.split(/\n\s*\n/)
			.flatMap((paragraph) =>
				paragraph.replaceAll(/\s+/g, " ").split(/(?<=[.!?]) /),
			);
		for (const line of [...loadReadme.split("\n"), ...sentences]) {
			const isLocalDiagnostic = LOCAL_DIAGNOSTIC_MARKERS.some((marker) =>
				line.includes(marker),
			);
			const claimsHostedEvidence = HOSTED_EVIDENCE_WORDS.some((word) =>
				line.includes(word),
			);
			if (isLocalDiagnostic && claimsHostedEvidence) {
				report(
					location,
					"the local soak.ts diagnostic must not be described as H7, release, or soak-long evidence",
				);
				break;
			}
		}
	}
}
