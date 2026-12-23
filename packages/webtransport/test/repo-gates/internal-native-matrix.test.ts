import { expect, test } from "bun:test";
import {
	android,
	required,
	verify,
} from "../../../../tools/interop/native-matrix.ts";

test("native qualification needs each browser and every exchange on the same commit", () => {
	const sha = "a".repeat(40);
	const rows = required.map((product) => {
		const mobile = Object.hasOwn(android, product);
		const apple = product.startsWith("safari");
		const ua = apple
			? "Version/27.2 Safari/605.1"
			: product.startsWith("firefox")
				? "Firefox/161.0"
				: product === "samsung-internet"
					? "SamsungBrowser/27.0"
					: product === "opera"
						? "OPR/142"
						: product === "edge"
							? "Edg/159"
							: "Chrome/158";
		return {
			product,
			device: "test",
			platform: mobile
				? "android"
				: product === "safari-ios"
					? "ios"
					: "darwin",
			version: "27.2",
			commit: sha,
			certificate: "pinned",
			result: {
				ua:
					(mobile ? "Android " : product === "safari-ios" ? "iPhone " : "") +
					ua,
				capability: true,
				steps: [
					"ready",
					"datagram",
					"bidi-fin",
					"uni-fin",
					"closed",
					"wrong-pin",
				],
			},
		};
	});
	expect(() => verify(rows, sha)).not.toThrow();
	for (const row of rows) {
		const rest = rows.filter((r) => r !== row);
		expect(() => verify(rest, sha)).toThrow("missing browser");
		expect(() => verify([...rows, row], sha)).toThrow("duplicate");
		expect(() =>
			verify([...rest, { ...row, commit: "b".repeat(40) }], sha),
		).toThrow("commit");
		for (const step of row.result.steps) {
			const steps = row.result.steps.filter((s) => s !== step);
			expect(() =>
				verify([...rest, { ...row, result: { ...row.result, steps } }], sha),
			).toThrow("incomplete");
		}
	}
	const sim = rows.map((r) =>
		r.product === "safari-ios" ? { ...r, product: "ios-simulator" } : r,
	);
	expect(() => verify(sim, sha)).toThrow("safari-ios");
});
