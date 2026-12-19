import { readdirSync } from "node:fs";
import { resolve } from "node:path";
import {
	exists,
	POLICY_PATH,
	type Policy,
	ROOT,
	read,
	report,
} from "./context.ts";
import { manifestPaths } from "./manifests.ts";
import { findAttributes } from "./rust-attrs.ts";

// Test-only switches must be listed in the policy so they get this check.
const SUSPECT = /insecure|dangerous|unsafe|test|dev-|mock|fake/i;
const WASM_BUILD = "crates/wasm/build-wasm.sh";
const NATIVE_BUILD = "scripts/build-native.ts";
const PRODUCTION_BUILD =
	/cargo\s+build|build-wasm\.sh\s+(dist|web)|build:wasm:(dist|web)|build:native|build-native\.ts|napi\s+build/;
const PKG_BRANCH = 'if [ "$MODE" = "pkg" ]; then';

type Toml = Record<string, unknown>;
const obj = (v: unknown) =>
	v && typeof v === "object" ? (v as Record<string, unknown>) : {};

function dependencyTables(toml: Toml): Record<string, unknown>[] {
	const tables = [obj(toml.dependencies), obj(toml["build-dependencies"])];
	for (const target of Object.values(obj(toml.target)))
		tables.push(
			obj(obj(target).dependencies),
			obj(obj(target)["build-dependencies"]),
		);
	return tables;
}

function checkFeatures(policy: Policy): Map<string, string[]> {
	const byCrate = new Map<string, string[]>();
	const manifests = manifestPaths();
	const parsed = new Map(
		manifests.map((m) => [m, Bun.TOML.parse(read(m)) as Toml]),
	);
	for (const [rel, toml] of parsed) {
		const reviewed = policy.insecureFeatures[rel] ?? {};
		const features = obj(toml.features) as Record<string, string[]>;
		for (const name of Object.keys(features))
			if (SUSPECT.test(name) && !(name in reviewed))
				report(
					rel,
					`feature ${name} looks test-only; list it in insecureFeatures in ${POLICY_PATH} so production builds are checked for it`,
				);
		for (const name of Object.keys(reviewed)) {
			for (const [feature, enables] of Object.entries(features))
				if (feature !== name && (enables ?? []).includes(name))
					report(
						rel,
						`feature ${feature} enables the test-only feature ${name}${feature === "default" ? " by default" : ""}, so it would reach production builds`,
					);
		}
		const pkg = obj(toml.package).name;
		if (typeof pkg === "string" && Object.keys(reviewed).length > 0)
			byCrate.set(pkg, Object.keys(reviewed));
	}
	for (const [rel, toml] of parsed)
		for (const table of dependencyTables(toml))
			for (const [key, spec] of Object.entries(table)) {
				const name = String(obj(spec).package ?? key);
				const enabled = (obj(spec).features as string[] | undefined) ?? [];
				for (const bad of byCrate.get(name) ?? [])
					if (enabled.includes(bad))
						report(
							rel,
							`a non-dev dependency on ${name} enables the test-only feature ${bad}`,
						);
			}
	return byCrate;
}

function checkGuards(policy: Policy): void {
	for (const reviewed of Object.values(policy.insecureFeatures))
		for (const [feature, guard] of Object.entries(reviewed)) {
			const src = exists(guard) ? read(guard) : "";
			const want = `cfg(all(feature = "${feature}", wt_ship_production))`;
			const held = findAttributes(src).some(
				(a) =>
					!a.inner &&
					a.body === want &&
					/^\s*compile_error!/.test(src.slice(a.end)),
			);
			if (!held)
				report(
					guard,
					`lost the #[${want}] compile_error! guard that fails a shipped build enabling ${feature}`,
				);
		}
}

function checkWasmBuild(features: string[]): void {
	const lines = read(WASM_BUILD).split("\n");
	let shipCfg = false;
	lines.forEach((line, i) => {
		if (/RUSTFLAGS=.*--cfg wt_ship_production/.test(line)) shipCfg = true;
		if (line.trim().startsWith("#")) return;
		if (!/\bbuild\b/.test(line) || !/cargo|CARGO/.test(line)) return;
		const insecure =
			/--all-features/.test(line) || features.some((f) => line.includes(f));
		if (insecure && lines[i - 1]?.trim() !== PKG_BRANCH)
			report(
				`${WASM_BUILD}:${i + 1}`,
				"enables a test-only feature outside the pkg (test) build; dist and web builds must not",
			);
	});
	if (!shipCfg)
		report(
			WASM_BUILD,
			"production builds must set RUSTFLAGS --cfg wt_ship_production so a test-only feature fails to compile",
		);
}

function checkCallers(features: string[]): void {
	const leak = (text: string) =>
		/--all-features|"-F"|--features/.test(text) ||
		features.some((f) => text.includes(f));
	if (leak(read(NATIVE_BUILD)))
		report(
			NATIVE_BUILD,
			"the addon release build must not pass cargo features; production builds use the default feature set",
		);
	const scripts = obj(JSON.parse(read("package.json")).scripts) as Record<
		string,
		string
	>;
	for (const [name, cmd] of Object.entries(scripts))
		if (
			(PRODUCTION_BUILD.test(name) || PRODUCTION_BUILD.test(cmd)) &&
			leak(cmd)
		)
			report(
				"package.json",
				`script ${name} passes a cargo feature to a production build`,
			);
	const dir = resolve(ROOT, ".github/workflows");
	for (const file of exists(".github/workflows") ? readdirSync(dir) : []) {
		if (!/\.ya?ml$/.test(file)) continue;
		read(`.github/workflows/${file}`)
			.split("\n")
			.forEach((line, i) => {
				if (PRODUCTION_BUILD.test(line) && leak(line))
					report(
						`.github/workflows/${file}:${i + 1}`,
						"passes a test-only feature to a production build",
					);
			});
	}
}

export function checkInsecureFeatures(policy: Policy): void {
	const byCrate = checkFeatures(policy);
	const features = [...byCrate.values()].flat();
	checkGuards(policy);
	checkWasmBuild(features);
	checkCallers(features);
}
