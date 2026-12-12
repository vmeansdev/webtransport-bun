import { describe, expect, it } from "bun:test";
import { copyFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { __TESTING__ } from "../../../src/internal.js";
import { childResult, runChild } from "../../helpers/child.js";

describe("internal native addon loader", () => {
	it("records candidate-specific root causes when load fails", () => {
		const result = __TESTING__.tryLoadNativeAddonForTests(
			(request: string) => {
				throw new Error(`missing module for ${request}`);
			},
			["/base-a", "/base-b"],
			["addon-a.node", "addon-b.node"],
		);

		expect(result.addon).toBeUndefined();
		expect(result.failures.length).toBe(4);
		expect(result.failures[0]?.request).toBe("/base-a/addon-a.node");
		expect(result.failures[0]?.message).toContain("missing module");
	});

	it("formats a stable diagnostic message with attempts and causes", () => {
		const msg = __TESTING__.buildNativeAddonLoadErrorMessageForTests([
			{ request: "/x/one.node", message: "dlopen failed" },
			{ request: "/x/two.node", message: "wrong architecture" },
		]);

		expect(msg).toContain("Native addon not loaded");
		expect(msg).toContain("/x/one.node");
		expect(msg).toContain("dlopen failed");
		expect(msg).toContain("/x/two.node");
		expect(msg).toContain("wrong architecture");
	});

	it("parses an explicit addon override path from env", () => {
		expect(
			__TESTING__.nativeAddonOverrideRequestsFromEnvForTests(
				" /tmp/webtransport-seam.node ",
			),
		).toEqual(["/tmp/webtransport-seam.node"]);
		expect(
			__TESTING__.nativeAddonOverrideRequestsFromEnvForTests("   "),
		).toEqual([]);
	});

	it("does not fall back when an explicit addon override fails", () => {
		const attempts: string[] = [];
		const fallbackAddon = { source: "default-candidate" };
		const result = __TESTING__.tryLoadNativeAddonForTests(
			(request: string) => {
				attempts.push(request);
				if (request === "/tmp/missing-override.node") {
					throw new Error("explicit override missing");
				}
				return fallbackAddon;
			},
			["/base"],
			["fallback.node"],
			["/tmp/missing-override.node"],
		);

		expect(result.addon).toBeUndefined();
		expect(attempts).toEqual(["/tmp/missing-override.node"]);
		expect(result.failures).toEqual([
			{
				request: "/tmp/missing-override.node",
				message: "explicit override missing",
			},
		]);
	});
});

describe("one native addon copy per process", () => {
	it("refuses a second copy from another path instead of crashing", async () => {
		const dir = mkdtempSync(join(tmpdir(), "wt-addon-copy-"));
		try {
			const copy = join(dir, "webtransport-native.node");
			const loaded = __TESTING__.nativeAddonPathForTests();
			expect(loaded).toBeString();
			copyFileSync(loaded as string, copy);
			const run = await runChild(
				`const { __TESTING__ } = await import(INTERNAL_MODULE);
const first = __TESTING__.nativeAddonPathForTests();
const again = __TESTING__.requireNativeAddonForTests(first) === __TESTING__.nativeAddonForTests;
let refused = "";
try {
	__TESTING__.requireNativeAddonForTests(${JSON.stringify(copy)});
} catch (err) {
	refused = String(err instanceof Error ? err.message : err);
}
report({ first, again, refused });`,
				{ WEBTRANSPORT_NATIVE_ADDON_PATH: undefined },
			);
			const result = childResult(run);
			expect(result.again).toBe(true);
			expect(result.refused).toContain("another copy of the native addon");
			expect(result.refused).toContain(result.first);
			expect(result.refused).toContain(copy);
		} finally {
			rmSync(dir, { recursive: true, force: true });
		}
	}, 30_000);

	it("checks paths through the injected registry", () => {
		const registry: { path?: string } = {};
		const loads: string[] = [];
		const load = __TESTING__.singleAddonCopyForTests(
			(request: string) => {
				loads.push(request);
				return { request };
			},
			registry,
			(p: string) => p.replace("/link/", "/real/"),
		);
		load("/link/a.node");
		expect(registry.path).toBe("/real/a.node");
		load("/real/a.node");
		expect(() => load("/other/a.node")).toThrow(
			"another copy of the native addon is already loaded",
		);
		expect(loads).toEqual(["/link/a.node", "/real/a.node"]);
	});

	it("leaves the registry empty when the load fails", () => {
		const registry: { path?: string } = {};
		const load = __TESTING__.singleAddonCopyForTests(
			() => {
				throw new Error("dlopen failed");
			},
			registry,
			(p: string) => p,
		);
		expect(() => load("/x/a.node")).toThrow("dlopen failed");
		expect(registry.path).toBeUndefined();
	});
});
