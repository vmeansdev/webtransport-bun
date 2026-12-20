#!/usr/bin/env bun
/**
 * Rust lint policy gate. Keeps the lint configuration from being weakened
 * without a reviewed diff:
 *  1. Every first-party manifest's lint table matches the snapshot in
 *     docs/rust-lints/policy.json, as does the root clippy.toml. The shared
 *     table keeps the guide's floor and only denies or forbids.
 *  2. Root workspace members set exactly `[lints] workspace = true`; the
 *     standalone crates carry their own table at parity, minus reviewed
 *     exceptions. No nested clippy.toml or .clippy.toml at any depth.
 *  3. No lint level is lowered outside the tables: no -A/-W/--cap-lints in
 *     a cargo config, CI RUSTFLAGS, clippy arguments or package and shell
 *     scripts, and no CLIPPY_CONF_DIR. The test workflow keeps running this
 *     gate and workspace clippy.
 *  4. First-party Rust has no #[allow]/#[warn], every #[expect] has a reason,
 *     #[ignore] only on reviewed tests, and pinned #![forbid(unsafe_code)]
 *     attributes stay.
 *  5. Test-only features (dev-insecure) stay out of default features,
 *     non-dev dependencies and the production wasm and addon builds, and the
 *     compile_error! guard against a shipped dev-insecure build stays.
 *  6. The addon settles every promise through promise_napi: no #[napi]
 *     async fn (cfg_attr included) and no Env::spawn_future,
 *     execute_tokio_future, Env::create_deferred, JsDeferred or AsyncTask in
 *     crates/native/src (napi-rs's JsDeferred aborted a terminated Node
 *     worker; AsyncTask is a second settle path nobody has reviewed).
 *
 *   bun scripts/check-rust-lints.ts           check
 *   bun scripts/check-rust-lints.ts --update  accept the current lint tables
 */
import { writeFileSync } from "node:fs";
import { resolve } from "node:path";
import {
	POLICY_PATH,
	ROOT,
	read,
	readPolicy,
	rootOverride,
	violations,
} from "./checks/rust-lints/context.ts";
import { checkCiSteps } from "./checks/rust-lints/ci.ts";
import { checkLintFlags } from "./checks/rust-lints/flags.ts";
import { checkInsecureFeatures } from "./checks/rust-lints/insecure.ts";
import {
	checkClippyConfig,
	checkManifests,
	updatedManifests,
} from "./checks/rust-lints/manifests.ts";
import { checkNapiPromises } from "./checks/rust-lints/napi-promises.ts";
import { checkSources } from "./checks/rust-lints/sources.ts";

if (process.env.CHECK_RUST_LINTS_ROOT && rootOverride === undefined) {
	console.error(
		"check-rust-lints: ignoring CHECK_RUST_LINTS_ROOT (set CHECK_RUST_LINTS_ROOT_UNSAFE_TEST_SEAM=1 to honor it in tests)",
	);
}

const policy = readPolicy();
if (process.argv.includes("--update")) {
	policy.manifests = updatedManifests();
	policy.clippyToml = Bun.TOML.parse(read("clippy.toml")) as Record<
		string,
		unknown
	>;
	writeFileSync(
		resolve(ROOT, POLICY_PATH),
		`${JSON.stringify(policy, null, "\t")}\n`,
	);
	// Keep the snapshot in the repository's formatting so an update shows
	// only the policy change in review.
	// The pinned Biome from this checkout's node_modules; never a download.
	const biome = resolve(import.meta.dir, "../node_modules/.bin/biome");
	const format = Bun.spawnSync([biome, "format", "--write", POLICY_PATH], {
		cwd: ROOT,
		stdout: "ignore",
		stderr: "inherit",
	});
	if (!format.success) process.exit(format.exitCode || 1);
	console.log(
		`rust lint policy: wrote ${Object.keys(policy.manifests).length} lint tables to ${POLICY_PATH}`,
	);
	process.exit(0);
}

const manifests = checkManifests(policy);
checkClippyConfig(policy);
checkLintFlags();
checkCiSteps();
const stats = checkSources(policy);
checkInsecureFeatures(policy);
const napiItems = checkNapiPromises();

if (violations.length > 0) {
	for (const v of violations) console.error(`${v.location}: ${v.message}`);
	console.error(`rust lint policy failed (${violations.length} violation(s))`);
	process.exit(1);
}
console.log(
	`rust lint policy passed: ${manifests} manifests, ${stats.files} Rust files, ${stats.expects} #[expect] with reasons, ${stats.ignored} reviewed #[ignore], ${napiItems} #[napi] items with no async fn`,
);
