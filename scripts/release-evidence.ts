#!/usr/bin/env bun
/**
 * Release evidence lifecycle: package -> upload -> import -> verify.
 *
 * Evidence files are GitHub Release assets of the candidate pre-release; the
 * repository only carries the checksum manifest
 * (`docs/release-evidence-manifest.json`). See docs/RELEASE_CHECKLIST.md.
 *
 *   bind     --commit <sha> --tag <vX.Y.Z-rc.N> [--package-version <v>] [--reset]
 *   package  --claim <id>... --input <path>... --local <description>   (local producers only)
 *            [--id <entry-id>] [--status passed|failed] [--bundle] [--out-dir <dir>]
 *            [--fragment <file> --commit <sha> [--tag <tag>]] [--repo-root <path>...]
 *            [--redact-host-paths] [--forbid <literal>...]
 *   fetch    --run <id> --artifact <name> [--workflow <name>] [--select <subpath>...] --claim <id>...
 *            [--fragment <file> --commit <sha> [--tag <tag>]] [--out-dir <dir>] [--repo-root <path>...]
 *            [--redact-host-paths]   (CI evidence: the run is read back from the Actions API --
 *            same repository, a producer the candidate's claim registry names for every --claim
 *            (workflow file path + reviewed sha256, job, artifact glob), head SHA = candidate,
 *            concluded success, or the in-progress
 *            run packaging its own evidence from inside itself -- and the bytes are the named
 *            artifact's, whose id/name/digest are recorded and re-checked by verify)
 *   import   --fragment <file>... | --from-release
 *   upload   [--tag <tag>] [--assets-dir <dir>] [--fragment <file>] [--create-prerelease] [--execute]
 *   verify   [--ga-tag <vX.Y.Z>] [--require-ready | --integrity-only] [--json]
 *   scan     --schema <content schema> --input <path>...   (pre-publication gate for release
 *            files attached outside upload: privacy re-scan + content allowlist)
 *            [--assets-dir <dir>]   (audit only: reads assets from disk; never promotable)
 *
 * Every command takes `--root <dir>` (default: this checkout) and `--repo
 * <owner/name>` (default: the manifest's repository). `upload` is a dry run
 * unless `--execute` is given, and never creates a release unless
 * `--create-prerelease` is also given. Nothing here creates tags.
 *
 * Every `passed` entry must carry the positive proof its claim's entry in
 * docs/release-claims.json requires (scripts/release-claims.ts); packaging
 * and verification both enforce it.
 */
import {
	type Args,
	parseArgs,
	UsageError,
} from "./release-evidence/cli/args.ts";
import { bind } from "./release-evidence/cli/bind.ts";
import { fetchCommand } from "./release-evidence/cli/fetch.ts";
import { importCommand } from "./release-evidence/cli/import-fragments.ts";
import { packageCommand } from "./release-evidence/cli/package-evidence.ts";
import { scanCommand } from "./release-evidence/cli/scan.ts";
import { uploadCommand } from "./release-evidence/cli/upload.ts";
import { verifyCommand } from "./release-evidence/cli/verify.ts";

const COMMANDS: Record<string, (args: Args) => void> = {
	bind,
	package: packageCommand,
	fetch: fetchCommand,
	import: importCommand,
	upload: uploadCommand,
	verify: verifyCommand,
	scan: scanCommand,
};

if (import.meta.main) {
	try {
		const args = parseArgs(Bun.argv.slice(2));
		const run = COMMANDS[args.command];
		if (!run)
			throw new UsageError(
				`unknown command ${JSON.stringify(args.command)}; expected ${Object.keys(COMMANDS).join(", ")}`,
			);
		run(args);
	} catch (error) {
		const message = error instanceof Error ? error.message : String(error);
		console.error(`release-evidence: ${message}`);
		process.exit(error instanceof UsageError ? 2 : 1);
	}
}
