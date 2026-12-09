import { readdirSync } from "node:fs";
import { join } from "node:path";

export const PARITY_TEST_DIR = "packages/webtransport/test/parity";
/** Nine suites exist today; fewer means suites were lost, not that parity
 * shrank. Raise it when a suite is added. */
export const MIN_PARITY_SUITES = 9;

export function parityTestFiles(root = "."): string[] {
	return readdirSync(join(root, PARITY_TEST_DIR))
		.filter((name) => /^parity-[a-z0-9-]+\.test\.ts$/.test(name))
		.sort()
		.map((name) => `${PARITY_TEST_DIR}/${name}`);
}
