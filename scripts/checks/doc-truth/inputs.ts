import { resolve } from "node:path";

// CHECK_DOC_TRUTH_ROOT is a test-only seam (internal-doc-truth.test.ts points
// the checker at synthetic trees). Honoring it unconditionally would let a CI
// invocation silently validate a different tree, so it requires the explicit
// opt-in flag the test sets alongside it.
export const rootOverride =
	process.env.CHECK_DOC_TRUTH_ROOT_UNSAFE_TEST_SEAM === "1"
		? process.env.CHECK_DOC_TRUTH_ROOT
		: undefined;
export const ROOT = resolve(
	rootOverride ?? resolve(import.meta.dir, "..", "..", ".."),
);
export const AGENTS_PATH = resolve(ROOT, "AGENTS.md");
export const DOCS_DIR = resolve(ROOT, "docs");
export const STATUS_PATH = resolve(ROOT, "docs", "release-status.json");
export const CLAIM_REGISTRY_PATH = resolve(ROOT, "docs", "release-claims.json");
export const EVIDENCE_MANIFEST_PATH = resolve(
	ROOT,
	"docs",
	"release-evidence-manifest.json",
);
export const ARCHITECTURE_PATH = resolve(ROOT, "docs", "ARCHITECTURE.md");
export const OPERATIONS_PATH = resolve(ROOT, "docs", "OPERATIONS.md");
export const FAQ_PATH = resolve(ROOT, "docs", "FAQ.md");
export const COMPATIBILITY_PATH = resolve(ROOT, "docs", "COMPATIBILITY.md");
export const CI_PATH = resolve(ROOT, "docs", "CI.md");
export const RELEASE_CHECKLIST_PATH = resolve(
	ROOT,
	"docs",
	"RELEASE_CHECKLIST.md",
);
export const LOAD_README_PATH = resolve(ROOT, "tools", "load", "README.md");
export const ROOT_README_PATH = resolve(ROOT, "README.md");
export const PACKAGE_README_PATH = resolve(
	ROOT,
	"packages",
	"webtransport",
	"README.md",
);
export const HISTORICAL_HARDENING_PLAN_PATH = resolve(
	ROOT,
	"docs",
	"RELEASE_1.0_HARDENING_PLAN.md",
);
export const RUNTIME_SOURCE_PATH = resolve(
	ROOT,
	"crates",
	"core",
	"src",
	"engine",
	"runtimes.rs",
);
export const SHA40 = /^[0-9a-f]{40}$/;
export const SESSION_NAPI_SOURCE_PATH = resolve(
	ROOT,
	"crates",
	"native",
	"src",
	"session_napi.rs",
);
const CLIENT_SOURCE_DIR = resolve(ROOT, "crates", "native", "src", "client");
export const CLIENT_SESSION_HANDLE_PATH = resolve(
	CLIENT_SOURCE_DIR,
	"session_handle.rs",
);
export const CLIENT_SESSION_OPS_PATH = resolve(
	CLIENT_SOURCE_DIR,
	"session_ops.rs",
);
