export type Backend = "native" | "wasm";
export type CaseStatus = "passed" | "failed" | "skipped" | "todo";

export interface ParityCase {
	/** Enclosing `describe` titles, outermost first. Kept apart from the
	 * title: joined, a describe ending in ")" and an identifier-heavy title
	 * read as one opaque run to the evidence content check. */
	describe: string[];
	name: string;
	status: CaseStatus;
	line: number;
	durationMs: number;
}

export interface ParitySuite {
	file: string;
	tests: number;
	passed: number;
	failed: number;
	skipped: number;
	durationMs: number;
	cases: ParityCase[];
}

export interface BackendRun {
	backend: Backend;
	command: string[];
	env: Record<string, string>;
	exitCode: number;
	startedAt: string;
	finishedAt: string;
	report: string;
}

export interface BackendEvidence {
	backend: Backend;
	passed: boolean;
	problems: string[];
	command: string[];
	env: Record<string, string>;
	exitCode: number;
	startedAt: string;
	finishedAt: string;
	durationMs: number;
	reporter: { format: "junit"; bytes: number; sha256: string };
	totals: { tests: number; passed: number; failed: number; skipped: number };
	suites: ParitySuite[];
}

export interface ParityEvidence {
	schemaVersion: 1;
	suite: "parity";
	passed: boolean;
	commit: string;
	ref: string;
	generatedAt: string;
	platform: { os: string; arch: string; runtime: string };
	toolchain: { name: "bun"; version: string };
	expectedSuites: string[];
	backends: BackendEvidence[];
}
