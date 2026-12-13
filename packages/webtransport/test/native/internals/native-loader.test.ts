import { describe, expect, it } from "bun:test";
import { existsSync } from "node:fs";
import { resolve, sep } from "node:path";
import {
	candidateAddonPaths,
	detectLibc,
	NATIVE_ADDON_OVERRIDE_ENV,
	resolveNativeTarget,
	SUPPORTED_NATIVE_TARGETS,
	unsupportedPlatformMessage,
} from "../../../src/native/native-loader.js";

// Built with `resolve` so the fixtures are in the platform's own path form:
// the loader resolves its candidates the same way, and on Windows that means a
// drive letter and backslashes.
const PKG = resolve("/app/node_modules/@webtransport-bun/webtransport");
const PACKAGED_DIR = resolve(PKG, "dist");
const REPO = resolve("/work/webtransport-bun");
const WORKSPACE_DIR = resolve(REPO, "packages/webtransport/src");
const CRATE_MANIFEST = resolve(REPO, "crates/native/Cargo.toml");
const ADDON = "webtransport-native.darwin-arm64.node";

function layout(files: string[]) {
	const present = new Set(files);
	return (p: string) => present.has(p);
}

const darwin = { platform: "darwin", arch: "arm64", libc: null } as const;

// Independent release matrix from docs/COMPATIBILITY.md.
const shipped = [
	"darwin-arm64",
	"darwin-x64",
	"linux-x64-gnu",
	"win32-x64-msvc",
] as const;

describe("resolveNativeTarget", () => {
	it("names the four shipped prebuilds", () => {
		const resolved = [
			resolveNativeTarget("darwin", "arm64", null),
			resolveNativeTarget("darwin", "x64", null),
			resolveNativeTarget("linux", "x64", "glibc"),
			resolveNativeTarget("win32", "x64", null),
		].map((r) => (r.supported ? r.target : r.reason));
		expect(resolved).toEqual([...shipped]);
		expect([...SUPPORTED_NATIVE_TARGETS].sort()).toEqual([...shipped].sort());
	});

	it("treats glibc detection failure (null) on linux-x64 as glibc", () => {
		expect(resolveNativeTarget("linux", "x64", null)).toEqual({
			supported: true,
			target: "linux-x64-gnu",
		});
	});

	for (const [platform, arch, libc] of [
		["linux", "arm64", "glibc"],
		["win32", "arm64", null],
		["linux", "x64", "musl"],
		["freebsd", "x64", null],
	] as const) {
		it(`reports ${platform}-${arch}${libc ? `-${libc}` : ""} as unsupported with a clear message`, () => {
			const r = resolveNativeTarget(platform, arch, libc);
			expect(r.supported).toBe(false);
			if (r.supported) return;
			const msg = unsupportedPlatformMessage(platform, arch, libc, r.reason);
			expect(msg).toContain("Native addon not loaded");
			expect(msg).toContain(`${platform}-${arch}`);
			for (const t of shipped) expect(msg).toContain(t);
			expect(msg).toContain("docs/COMPATIBILITY.md");
		});
	}
});

describe("detectLibc", () => {
	const none = () => false;
	it("is null off linux", () => {
		expect(detectLibc("darwin", undefined, none, "arm64")).toBeNull();
	});
	it("is glibc when the report carries a glibc runtime version", () => {
		const report = {
			getReport: () => ({ header: { glibcVersionRuntime: "2.36" } }),
		};
		// An available musl loader must not override explicit glibc identification.
		expect(detectLibc("linux", report, () => true, "x64")).toBe("glibc");
	});
	it("is musl when no glibc version is reported and the musl loader exists", () => {
		const report = { getReport: () => ({ header: {} }) };
		const exists = (p: string) => p === "/lib/ld-musl-x86_64.so.1";
		expect(detectLibc("linux", report, exists, "x64")).toBe("musl");
		expect(
			detectLibc(
				"linux",
				report,
				(p) => p === "/lib/ld-musl-aarch64.so.1",
				"arm64",
			),
		).toBe("musl");
	});
	it("never throws and defaults to glibc", () => {
		const report = {
			getReport: () => {
				throw new Error("no report");
			},
		};
		expect(detectLibc("linux", report, none, "x64")).toBe("glibc");
		expect(detectLibc("linux", undefined, none, "x64")).toBe("glibc");
	});
});

describe("candidateAddonPaths", () => {
	it("a packaged layout only ever loads from inside the package directory", () => {
		const { paths, inWorkspace } = candidateAddonPaths({
			...darwin,
			moduleDir: PACKAGED_DIR,
			env: {},
			exists: layout([]),
		});
		expect(inWorkspace).toBe(false);
		expect(paths).toEqual([resolve(PKG, "prebuilds", ADDON)]);
		for (const p of paths) expect(p.startsWith(`${PKG}${sep}`)).toBe(true);
	});

	it("never offers a decoy node_modules/crates/native addon, even when it exists", () => {
		const decoyDir = resolve("/app/node_modules/crates/native");
		const decoy = resolve(decoyDir, ADDON);
		const { paths } = candidateAddonPaths({
			...darwin,
			moduleDir: PACKAGED_DIR,
			env: {},
			exists: layout([decoy, resolve(decoyDir, "Cargo.toml")]),
		});
		expect(paths).not.toContain(decoy);
		expect(paths.some((p) => p.includes(`${sep}crates${sep}`))).toBe(false);

		// The pre-fix search order ("../../../crates/native" first) resolved
		// to exactly that decoy from the packaged layout.
		const oldFirstBase = resolve(PACKAGED_DIR, "../../../crates/native");
		expect(resolve(oldFirstBase, ADDON)).toBe(decoy);
	});

	it("a workspace layout adds the repository development path after the prebuild", () => {
		const { paths, inWorkspace } = candidateAddonPaths({
			...darwin,
			moduleDir: WORKSPACE_DIR,
			env: {},
			exists: layout([CRATE_MANIFEST]),
		});
		expect(inWorkspace).toBe(true);
		expect(paths[0]).toBe(
			resolve(REPO, "packages/webtransport/prebuilds", ADDON),
		);
		expect(paths).toContain(resolve(REPO, "crates/native", ADDON));
	});

	it("a workspace-shaped path under node_modules is not the workspace", () => {
		const dir = resolve("/app/node_modules/pkg/packages/webtransport/dist");
		const { inWorkspace } = candidateAddonPaths({
			...darwin,
			moduleDir: dir,
			env: {},
			exists: () => true,
		});
		expect(inWorkspace).toBe(false);
	});

	it("a directory without the crate manifest is not the workspace", () => {
		const { inWorkspace } = candidateAddonPaths({
			...darwin,
			moduleDir: WORKSPACE_DIR,
			env: {},
			exists: layout([]),
		});
		expect(inWorkspace).toBe(false);
	});

	it("an explicit override is the only candidate", () => {
		const r = candidateAddonPaths({
			...darwin,
			moduleDir: WORKSPACE_DIR,
			env: { [NATIVE_ADDON_OVERRIDE_ENV]: " /tmp/x.node " },
			exists: layout([CRATE_MANIFEST]),
		});
		expect(r).toEqual({
			paths: ["/tmp/x.node"],
			overridden: true,
			inWorkspace: false,
		});
	});

	it("an unsupported platform has no packaged candidate", () => {
		const { paths } = candidateAddonPaths({
			platform: "linux",
			arch: "arm64",
			libc: "glibc",
			moduleDir: PACKAGED_DIR,
			env: {},
			exists: layout([]),
		});
		expect(paths).toEqual([]);
	});
});

describe("real loader", () => {
	const root = resolve(import.meta.dir, "../../../../..");
	const supported = resolveNativeTarget(
		process.platform,
		process.arch,
		detectLibc(
			process.platform,
			(process as unknown as { report?: Parameters<typeof detectLibc>[1] })
				.report,
			existsSync,
			process.arch,
		),
	).supported;
	async function runScript(code: string, env: Record<string, string> = {}) {
		const proc = Bun.spawn(["bun", "-e", code], {
			cwd: root,
			env: { ...process.env, ...env },
			stdout: "pipe",
			stderr: "pipe",
		});
		const timer = setTimeout(() => proc.kill(), 30_000);
		const [out, err, exitCode] = await Promise.all([
			new Response(proc.stdout).text(),
			new Response(proc.stderr).text(),
			proc.exited,
		]);
		clearTimeout(timer);
		return { out, err, exitCode };
	}

	it.skipIf(!supported)(
		"loads the addon and creates a server",
		async () => {
			const r = await runScript(`
			import { createServer } from "./packages/webtransport/src/index.ts";
			const s = createServer({ host: "127.0.0.1", port: 0, tls: { certPem: "", keyPem: "" }, onSession: () => {} });
			const port = s.address.port;
			await s.close();
			console.log("BOUND", port);
			process.exit(0);
		`);
			expect(r.out.trim()).toMatch(/^BOUND [1-9][0-9]{0,4}$/);
			expect(Number(r.out.trim().split(" ")[1])).toBeLessThanOrEqual(65535);
			expect(r.exitCode).toBe(0);
		},
		40_000,
	);

	it("a missing override fails without falling back", async () => {
		const r = await runScript(
			`
			import { createServer } from "./packages/webtransport/src/index.ts";
			try {
				createServer({ host: "127.0.0.1", port: 0, tls: { certPem: "", keyPem: "" }, onSession: () => {} });
				console.log("CREATED");
			} catch (e) { console.log("THREW", String(e.message).slice(0, 200)); }
			process.exit(0);
		`,
			{ [NATIVE_ADDON_OVERRIDE_ENV]: "/nonexistent/webtransport-native.node" },
		);
		expect(r.exitCode).toBe(0);
		expect(r.out).toContain("THREW Native addon not loaded");
		expect(r.out).toContain("/nonexistent/webtransport-native.node");
		expect(r.out).not.toContain("CREATED");
	}, 40_000);
});

it("reports an unsupported CPU separately from a missing explicit addon", () => {
	const file = new URL("../../../src/native/addon.ts", import.meta.url).href;
	const missing = resolve(import.meta.dir, "absent-override.node");
	for (const override of [undefined, missing]) {
		const env = { ...process.env };
		if (override) env[NATIVE_ADDON_OVERRIDE_ENV] = override;
		else delete env[NATIVE_ADDON_OVERRIDE_ENV];
		const result = Bun.spawnSync(
			[
				process.execPath,
				"-e",
				`
 Object.defineProperty(process,"arch",{value:"fixture-cpu"});
 const addon=await import(${JSON.stringify(file)});
 try{addon.getNativeOrThrow();}catch(e){console.log(JSON.stringify({name:e.name,code:e.code,message:e.message}));}
 `,
			],
			{ env, timeout: 5000 },
		);
		expect(result.exitCode).toBe(0);
		const failure = JSON.parse(result.stdout.toString());
		if (override) {
			expect(failure.message).toContain("Candidate load errors");
			expect(failure.message).toContain(missing);
			expect(failure.message).not.toContain("unsupported platform");
		} else {
			expect(failure.name).toBe("WebTransportError");
			expect(failure.code).toBe("E_INTERNAL");
			expect(failure.message).toContain("unsupported platform");
			const target = `${process.platform}-fixture-cpu`;
			expect(failure.message).toStartWith(
				`Native addon not loaded: unsupported platform ${target}`,
			);
			expect(failure.message).toContain(
				`no prebuilt addon is shipped for ${target}`,
			);
			if (process.platform === "linux") {
				expect(failure.message).toMatch(/linux-fixture-cpu \((glibc|musl)\):/);
			}
			expect(failure.message).toContain("/wasm");
		}
	}
});
