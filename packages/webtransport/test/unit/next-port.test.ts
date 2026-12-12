import { describe, expect, it } from "bun:test";
import { nextPort } from "../helpers/network.js";

describe("nextPort", () => {
	it("refuses a range that reaches the Linux ephemeral range", () => {
		expect(() => nextPort(31000, 2000)).toThrow("ephemeral");
		expect(() => nextPort(39000, 1000)).toThrow("ephemeral");
	});

	it("refuses privileged ports", () => {
		expect(() => nextPort(1000, 100)).toThrow("privileged");
	});

	it("accepts a range that ends just below 32768", () => {
		const port = nextPort(32668, 100);
		expect(port).toBeGreaterThanOrEqual(32668);
		expect(port).toBeLessThan(32768);
	});
});
