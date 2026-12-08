import {
	arr,
	ident,
	int,
	iso,
	lit,
	obj,
	path,
	sha40,
	sha256,
	str,
	text,
} from "./schema-builders.ts";

// ---------------------------------------------------------------------------
// Content schemas by name (referenced from docs/release-claims.json)

export const platform = obj({
	os: ident(32),
	arch: ident(32),
	runtime: ident(32),
});

export const commandRecord = obj({
	schemaVersion: int,
	kind: lit("command"),
	name: ident(80),
	commit: sha40,
	platform,
	toolchain: obj({ name: ident(32), version: ident(64) }),
	command: arr(text(400), 64),
	exitCode: int,
	startedAt: iso,
	finishedAt: iso,
	artifactSha256: sha256,
});

export const commandSummary = obj({
	schemaVersion: int,
	kind: lit("summary"),
	commit: sha40,
	generatedAt: iso,
	recordCount: int,
	records: arr(
		obj({
			name: ident(80),
			path: str({
				kind: "pattern",
				pattern: /^(?:commands\/)?[A-Za-z0-9._-]+\.json$/,
				label: "record path",
			}),
			artifactSha256: sha256,
		}),
		1000,
	),
});

export const npmPublishIdentity = obj({
	schemaVersion: int,
	repository: str({
		kind: "pattern",
		pattern: /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/,
		label: "repository",
	}),
	workflowPath: lit(".github/workflows/release.yml"),
	releaseRunId: int,
	releaseRunAttempt: int,
	candidateCommit: sha40,
	tag: str({
		kind: "pattern",
		pattern: /^v\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?$/,
		label: "release tag",
	}),
	packageVersion: str({
		kind: "pattern",
		pattern: /^\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?$/,
		label: "version",
	}),
	tarball: str({
		kind: "pattern",
		pattern: /^[A-Za-z0-9._-]+\.tgz$/,
		label: "tarball name",
	}),
	tarballSha256: sha256,
});

export const reviewRecord = obj(
	{
		schemaVersion: int,
		kind: lit("review"),
		commit: sha40,
		reviewer: text(120),
		scope: text(400),
		reviewedAt: iso,
		verdict: lit("pass", "fail"),
		findings: obj({ P0: int, P1: int, P2: int, P3: int, P4: int }),
		notes: text(2000),
	},
	["reviewedAt", "notes"],
);

export const noChangeConfirmation = obj(
	{
		schemaVersion: int,
		kind: lit("no-change-confirmation"),
		commit: sha40,
		frozenAt: iso,
		confirmedAt: iso,
		verdict: lit("pass", "fail"),
		changedFilesSinceFreeze: arr(path(), 10_000),
		notes: text(2000),
	},
	["confirmedAt", "notes"],
);
