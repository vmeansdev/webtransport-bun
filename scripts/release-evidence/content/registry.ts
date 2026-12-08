import {
	commandRecord,
	commandSummary,
	noChangeConfirmation,
	npmPublishIdentity,
	reviewRecord,
} from "./commands.ts";
import { distributedScale, soakAggregate } from "./distributed-soak.ts";
import { fuzzReleaseSmoke, llvmCovExport } from "./fuzz-coverage.ts";
import {
	faultMatrixEvidence,
	iwaEvidence,
	parityEvidence,
} from "./interop-parity.ts";
import { playwrightReport } from "./playwright.ts";
import type { Schema } from "./schema-builders.ts";

export const JSON_SCHEMAS: Record<string, Schema> = {
	"fault-matrix-evidence": faultMatrixEvidence,
	"command-record": commandRecord,
	"command-summary": commandSummary,
	"playwright-report": playwrightReport,
	"fuzz-release-smoke": fuzzReleaseSmoke,
	"llvm-cov-export": llvmCovExport,
	"distributed-scale-artifact": distributedScale,
	"npm-publish-identity": npmPublishIdentity,
	"parity-evidence": parityEvidence,
	"soak-aggregate": soakAggregate,
	"iwa-evidence": iwaEvidence,
	"review-record": reviewRecord,
	"no-change-confirmation": noChangeConfirmation,
};

/** Line grammars for declared text members. */
export const TEXT_SCHEMAS: Record<string, { line: RegExp; maxBytes: number }> =
	{
		// Bun's LCOV output.
		lcov: {
			line: /^(?:TN:[A-Za-z0-9_ .-]*|SF:[A-Za-z0-9 ._/<>@+\-[\]~]+|FN:\d+(?:,\d+)?,[A-Za-z0-9_$.<>@ #-]*|FNDA:\d+,[A-Za-z0-9_$.<>@ #-]*|FNF:\d+|FNH:\d+|DA:\d+,\d+(?:,[A-Za-z0-9+/=]*)?|LF:\d+|LH:\d+|BRDA:\d+,\d+,\d+,(?:\d+|-)|BRF:\d+|BRH:\d+|end_of_record|)$/,
			maxBytes: 64 * 1024 * 1024,
		},
	};

export const CONTENT_SCHEMA_NAMES = new Set([
	...Object.keys(JSON_SCHEMAS),
	...Object.keys(TEXT_SCHEMAS),
]);
