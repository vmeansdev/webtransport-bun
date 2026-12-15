import { describe, expect, it } from "bun:test";
import { nextRelayPort } from "../helpers/network.js";

describe("nextRelayPort", () => {
	it("refuses a range that reaches the Linux ephemeral range", () => {
		expect(() => nextRelayPort(31000, 2000)).toThrow("ephemeral");
		expect(() => nextRelayPort(39000, 1000)).toThrow("ephemeral");
	});

	it("refuses privileged ports", () => {
		expect(() => nextRelayPort(1000, 100)).toThrow("privileged");
	});

	it("accepts a range that ends just below 32768", () => {
		const port = nextRelayPort(32668, 100);
		expect(port).toBeGreaterThanOrEqual(32668);
		expect(port).toBeLessThan(32768);
	});
});

// A JS set cannot reserve a kernel port across parallel Bun workers.
it("keeps synthetic port allocators out of native and sink fixtures", async () => {
	const root = import.meta.dir + "/..";
	const offenders: string[] = [];
	const files = [
		...new Bun.Glob("{native,sink}/**/*.ts").scanSync({
			cwd: root,
		}),
	];
	expect(files.length).toBeGreaterThan(0);
	for (const file of files) {
		const source = await Bun.file(root + "/" + file).text();
		if (/\b(?:nextPort|nextRelayPort|WT_TEST_PORT)\b/.test(source))
			offenders.push(file);
	}
	expect(offenders).toEqual([]);
});
