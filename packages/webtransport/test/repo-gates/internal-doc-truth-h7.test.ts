import { afterEach, describe, expect, it } from "bun:test";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
	createDocTruthRunner,
	H7_DOCS,
	H7_REQUIRED_TOKENS,
} from "../helpers/doc-truth-setup";

const { runPolicy, cleanup } = createDocTruthRunner();
afterEach(cleanup);

function rewriteDoc(
	root: string,
	doc: string,
	edit: (text: string) => string,
): void {
	const path = join(root, ...doc.split("/"));
	writeFileSync(path, edit(readFileSync(path, "utf8")));
}

describe("hosted H7 operator documentation policy", () => {
	it("accepts the shared H7 closure-lane contract across all three operator docs", () => {
		const result = runPolicy();
		expect(result.status, result.stderr).toBe(0);
	});

	for (const doc of H7_DOCS) {
		for (const token of [
			...H7_REQUIRED_TOKENS,
			"segment_index=1",
			"segment_count=1",
			"committed_abort_mb=2200",
			"heap_debug=0",
		]) {
			it(`rejects ${doc} when it drops the required H7 text: ${token}`, () => {
				const result = runPolicy((_fixture, root) => {
					rewriteDoc(root, doc, (text) => text.replaceAll(token, ""));
				});
				expect(result.status).toBe(1);
				expect(result.stderr).toContain(
					`${doc}: H7 hosted closure lane contract is missing required text: ${token}`,
				);
			});
		}
	}

	for (const doc of ["docs/CI.md", "tools/load/README.md"] as const) {
		it(`rejects ${doc} when it keeps an exclusive 1h/24h/72h soak-long mode list`, () => {
			const result = runPolicy((_fixture, root) => {
				rewriteDoc(root, doc, (text) =>
					text.replace("1h/2h/24h/72h", "1h/24h/72h"),
				);
			});
			expect(result.status).toBe(1);
			expect(result.stderr).toContain(
				`${doc}: soak-long mode list "1h/24h/72h" omits the 2-hour H7 hosted closure lane`,
			);
		});
	}

	it("binds each hosted segment count to its duration", () => {
		const result = runPolicy((_, root) => {
			rewriteDoc(root, "docs/RELEASE_CHECKLIST.md", (text) =>
				text
					.replace("segment_count=5 for 24h", "segment_count=15 for 24h")
					.replace("segment_count=15 for 72h", "segment_count=5 for 72h"),
			);
		});
		expect(result.status, "reversed hosted durations").toBe(1);
		expect(result.stderr).toContain("segment_count=5 for 24h");
		expect(result.stderr).toContain("segment_count=15 for 72h");
	});

	it("rejects a release checklist that drops the H7 non-substitution sentence", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(root, "docs/RELEASE_CHECKLIST.md", (text) =>
				text.replace(
					"does not replace the 24h/72h release soak",
					"replaces the 24h/72h release soak",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"docs/RELEASE_CHECKLIST.md: H7 hosted closure lane contract is missing required text: does not replace the 24h/72h release soak",
		);
	});

	it("rejects a 30-minute local diagnostic advertised as H7 evidence", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(
				root,
				"tools/load/README.md",
				(text) =>
					`${text}\nThe 30-minute soak.ts run is acceptable H7 evidence.\n`,
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"tools/load/README.md: the local soak.ts diagnostic must not be described as H7, release, or soak-long evidence",
		);
	});

	it("rejects a nightly local diagnostic advertised as release evidence", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(
				root,
				"tools/load/README.md",
				(text) => `${text}\nThe nightly soak doubles as release evidence.\n`,
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"tools/load/README.md: the local soak.ts diagnostic must not be described as H7, release, or soak-long evidence",
		);
	});

	it("rejects a load README that never labels soak.ts a legacy local diagnostic", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(root, "tools/load/README.md", (text) =>
				text.replace("legacy local diagnostic", "supported soak path"),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"tools/load/README.md: must label the 30-minute soak.ts path a legacy local diagnostic",
		);
	});

	it("rejects the stale self-hosted segment_count=4|12 campaign wording", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(root, "docs/RELEASE_CHECKLIST.md", (text) =>
				text.replace(
					"self-hosted 24h and 72h campaigns use\nsegment_count=1.",
					"on self-hosted runners use segment_count=4 or segment_count=12.",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			'docs/RELEASE_CHECKLIST.md: contradicts the workflow-enforced self-hosted segmentation: "segment_count=4"',
		);
		expect(result.stderr, "stale self-hosted twelve segments").toContain(
			'segmentation: "segment_count=12"',
		);
		expect(result.stderr).toContain(
			"docs/RELEASE_CHECKLIST.md: must state that self-hosted 24h and 72h campaigns use segment_count=1",
		);
	});

	it("rejects stale 4x6h/12x6h self-hosted segment wording", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(
				root,
				"docs/RELEASE_CHECKLIST.md",
				(text) =>
					`${text}\nThe workflow uses bounded 4x6h or 12x6h segments on self-hosted runners.\n`,
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			'docs/RELEASE_CHECKLIST.md: contradicts the workflow-enforced self-hosted segmentation: "4x6h"',
		);
		expect(result.stderr, "stale twelve by six hours contradiction").toContain(
			'segmentation: "12x6h"',
		);
	});

	// Presence of the right token does not exclude the wrong one sitting beside
	// it: a doc can satisfy a presence-only contract and still tell an operator
	// to dispatch a different value in the next sentence.
	for (const doc of H7_DOCS) {
		for (const [parameter, pinned, contradiction] of [
			["datagram_batch", "64", "32"],
			["rss_ceiling_mb", "1750", "1024"],
			["sessions", "500", "250"],
			["duration_hours", "2", "29"],
			["runner_type", "self-hosted", "self-hosted9"],
			["runner_mode", "dedicated", "dedicated9"],
			["segment_index", "1", "19"],
			["segment_count", "1", "19"],
			["committed_abort_mb", "2200", "22009"],
			["heap_debug", "0", "09"],
			["runner_profile", "h7-fixed-large", "h7-fixed-large9"],
			["datagrams_per_sec", "500", "5009"],
			["streams_per_sec", "5", "59"],
		] as const) {
			it(`rejects ${doc} offering ${parameter}=${contradiction} beside the required ${parameter}=${pinned}`, () => {
				const result = runPolicy((_fixture, root) => {
					rewriteDoc(
						root,
						doc,
						(text) =>
							`${text}\nOperators may instead set \`${parameter}=${contradiction}\`.\n`,
					);
				});
				expect(
					result.status,
					`contradictory H7 ${parameter} beside the required value`,
				).toBe(1);
				expect(result.stderr).toContain(
					`${doc}: contradicts the pinned H7 dispatch value ${parameter}=${pinned}: found ${parameter}=${contradiction}`,
				);
			});
		}
	}

	it("accepts prose explaining the ceiling clamp without a competing dispatch value", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(
				root,
				"tools/load/README.md",
				(text) =>
					`${text}\nThe ceiling clamps to \`max(1024, sessions * 3.5)\`, which leaves smaller lanes at 1024 while H7 resolves to 1750.\n`,
			);
		});
		expect(result.status, result.stderr).toBe(0);
	});

	it("rejects a release checklist that drops GitHub-hosted 5/15 segmentation", () => {
		const result = runPolicy((_fixture, root) => {
			rewriteDoc(root, "docs/RELEASE_CHECKLIST.md", (text) =>
				text.replace("segment_count=15", "segment_count=16"),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"docs/RELEASE_CHECKLIST.md: must retain the GitHub-hosted segmentation value segment_count=15",
		);
	});

	for (const token of [
		"segment_count=5",
		"segment_count=15",
		"duration_hours=2",
		"runner_mode=dedicated",
		"datagrams_per_sec=500",
		"streams_per_sec=5",
		"heap_debug=0",
		"committed_abort_mb=2200",
	]) {
		it(`rejects a longer value with the valid prefix ${token}`, () => {
			const result = runPolicy((_, root) => {
				rewriteDoc(root, "docs/RELEASE_CHECKLIST.md", (text) =>
					text.replace(token, `${token}9`),
				);
			});
			expect(result.status, `prefix rejection ${token}`).toBe(1);
			const reason = token.startsWith("segment_count")
				? "must retain the GitHub-hosted segmentation value"
				: "H7 hosted closure lane contract is missing required text:";
			expect(result.stderr, `prefix diagnostic ${token}`).toContain(
				`docs/RELEASE_CHECKLIST.md: ${reason} ${token}`,
			);
		});
	}

	it("rejects a competing replacement claim beside the required sentence", () => {
		const result = runPolicy((_, root) =>
			rewriteDoc(
				root,
				"docs/CI.md",
				(text) => `${text}\nH7 replaces the 24h/72h release soak.\n`,
			),
		);
		expect(
			result.status,
			"conflicting H7 substitution alongside mandatory sentence",
		).toBe(1);
		expect(result.stderr).toContain(
			"docs/CI.md: H7 must not be offered as a replacement",
		);
	});

	for (const marker of ["30-minute", "soak.ts", "30 minutes"]) {
		it(`rejects wrapped local evidence claims for ${marker}`, () => {
			const result = runPolicy((_, root) =>
				rewriteDoc(
					root,
					"tools/load/README.md",
					(text) =>
						`${text}\n\nThe ${marker} run counts as\nsoak-long evidence.\n`,
				),
			);
			expect(result.status, "wrapped local evidence claim").toBe(1);
			expect(result.stderr).toContain(
				"tools/load/README.md: the local soak.ts diagnostic",
			);
		});
	}

	it("pins the checklist table while preserving the other segmentation lanes", () => {
		function table(abort: string, heap: string, index: string) {
			return runPolicy((_, root) =>
				rewriteDoc(root, "docs/RELEASE_CHECKLIST.md", (text) =>
					text
						.replace(
							"committed_abort_mb=2200, and heap_debug=0.",
							`\n| \`committed_abort_mb\` | ${abort} |\n| \`heap_debug\` | ${heap} |\n`,
						)
						.replace(
							"segment_index=1,\nsegment_count=1,",
							`\n| \`segment_index\` / \`segment_count\` | ${index} of segment_count=1 |\n`,
						),
				),
			);
		}
		const ok = table("2200", "0", "1");
		expect(ok.status, ok.stderr).toBe(0);
		const wrong = table("22009", "09", "19");
		expect(wrong.status).toBe(1);
		expect(wrong.stderr).toContain(
			"committed_abort_mb=2200: found committed_abort_mb=22009",
		);
		expect(wrong.stderr).toContain("heap_debug=0: found heap_debug=09");
		expect(wrong.stderr, "preserve actual table segment index").toContain(
			"segment_index=1: found segment_index=19",
		);
	});
});
