import { resolve } from "node:path";
import { verifyRelease } from "../../release-evidence-lib.ts";
import { type Args, log, one, rootOf } from "./args.ts";

// --------------------------------------------------------------------------- verify

export function verifyCommand(args: Args): void {
	const root = rootOf(args);
	const assetsDir = one(args, "--assets-dir");
	const report = verifyRelease({
		root,
		assetsDir: assetsDir ? resolve(assetsDir) : undefined,
		gaTag: one(args, "--ga-tag"),
		requireReady: args.flags.has("--require-ready"),
		integrityOnly: args.flags.has("--integrity-only"),
	});
	if (args.flags.has("--json")) console.log(JSON.stringify(report, null, 2));
	for (const warning of report.warnings)
		console.warn(`release-evidence: warning: ${warning}`);
	if (report.failures.length > 0) {
		console.error("release-evidence: verify FAILED");
		for (const failure of report.failures) console.error(` - ${failure}`);
		process.exit(1);
	}
	log(
		report.mode === "release"
			? `verify passed: ${report.verifiedEntries} asset(s) for ${report.tag} at ${report.commit}`
			: `audit passed for ${report.verifiedEntries} local asset(s); this is not release verification`,
	);
}
