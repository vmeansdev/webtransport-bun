import { execFileSync } from "node:child_process";
export const bundles: Record<string, string> = {
	chrome: "com.google.Chrome",
	edge: "com.microsoft.edgemac",
	firefox: "org.mozilla.firefox",
	brave: "com.brave.Browser",
	opera: "com.operasoftware.Opera",
	safari: "com.apple.Safari",
};
export const android: Record<string, string> = {
	"chrome-android": "com.android.chrome",
	"firefox-android": "org.mozilla.firefox",
	"samsung-internet": "com.sec.android.app.sbrowser",
};
export const required = [
	...Object.keys(bundles),
	...Object.keys(android),
	"safari-ios",
];
export const commit = () =>
	execFileSync("git", ["rev-parse", "HEAD"], { encoding: "utf8" }).trim();
export type RecordRow = {
	product: string;
	version: string;
	platform: string;
	commit: string;
	device: string;
	result: { ua: string; capability: boolean; steps: string[]; error?: string };
	certificate: string;
};
export function check(row: RecordRow, sha: string) {
	const { product, version, platform, device, result, certificate } = row;
	if (
		![...required, "ios-simulator"].includes(product) ||
		row.commit !== sha ||
		!/^[a-f0-9]{40}$/.test(sha)
	)
		throw new Error("invalid product or commit");
	const mobile = Object.hasOwn(android, product);
	const apple = product === "safari-ios" || product === "ios-simulator";
	if (
		!/^\d+(\.\d+)+$/.test(version) ||
		!device ||
		!platform ||
		!result.ua ||
		result.capability !== true ||
		result.error !== undefined
	)
		throw new Error("incomplete browser proof");
	if (
		mobile
			? platform !== "android" || !result.ua.includes("Android")
			: apple
				? platform !== "ios" || !/iPhone|iPad/.test(result.ua)
				: !["darwin", "linux", "win32"].includes(platform) ||
					/Android|iPhone|iPad/.test(result.ua)
	)
		throw new Error("wrong browser platform");
	const ua = product.startsWith("firefox")
		? /Firefox\//
		: apple || product === "safari"
			? /Version\/.+Safari\//
			: product === "samsung-internet"
				? /SamsungBrowser\//
				: product === "edge"
					? /Edg\//
					: product === "opera"
						? /OPR\//
						: /Chrome\//;
	if (
		!ua.test(result.ua) ||
		(product.startsWith("chrome") &&
			/Edg\/|OPR\/|SamsungBrowser\//.test(result.ua))
	)
		throw new Error("unexpected browser engine");
	const expected = ["ready", "datagram", "bidi-fin", "uni-fin", "closed"];
	if (certificate === "pinned") expected.push("wrong-pin");
	else if (certificate !== "trusted")
		throw new Error("unknown certificate mode");
	if (JSON.stringify(result.steps) !== JSON.stringify(expected))
		throw new Error("incomplete native interop scenarios");
}
export function verify(rows: RecordRow[], sha: string) {
	const seen = new Set<string>();
	for (const row of rows) {
		check(row, sha);
		if (seen.has(row.product)) throw new Error("duplicate product");
		seen.add(row.product);
	}
	const missing = required.filter((p) => !seen.has(p));
	if (missing.length)
		throw new Error("missing browser evidence " + missing.join(", "));
}
if (import.meta.main) {
	const files = process.argv.slice(2);
	verify(
		await Promise.all(files.map((path) => Bun.file(path).json())),
		commit(),
	);
}
