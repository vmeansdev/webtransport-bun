import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { createPolicyRunner, PIN } from "../helpers/actions-policy-setup";

setDefaultTimeout(30_000);

const { runPolicy, cleanup } = createPolicyRunner();
afterEach(cleanup);

describe("GitHub Actions release policy", () => {
	it("rejects mutable action references and floating tool versions", () => {
		const result = runPolicy(`
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: oven-sh/setup-bun@${PIN}
        with:
          bun-version: latest
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("40-character commit SHA");
		expect(result.stderr).toContain(
			"bun-version must be an exact three-part version",
		);
	});

	it("accepts exact tool versions sourced from matrix include lanes", () => {
		const result = runPolicy(`
jobs:
  package-consumers:
    permissions:
      contents: read
    runs-on: \${{ matrix.os }}
    strategy:
      matrix:
        include:
          - os: ubuntu-latest
            node-version: 18.20.4
          - os: ubuntu-latest
            node-version: 20.19.0
          - os: ubuntu-latest
            node-version: 22.23.1
    steps:
      - uses: actions/checkout@${PIN}
      - uses: actions/setup-node@${PIN}
        with:
          node-version: \${{ matrix.node-version }}
`);
		expect(result.status).toBe(0);
		expect(result.stdout).toContain("policy passed");
	});

	it("rejects workflow-wide write access and checkout without job-scoped read access", () => {
		const result = runPolicy(`
permissions:
  contents: write
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("write permission must be scoped");
		expect(result.stderr).toContain("must explicitly grant contents: read");
	});

	it("rejects exact versions that are absent from the release toolchain policy", () => {
		const result = runPolicy(`
jobs:
  test:
    permissions:
      contents: read
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
      - uses: oven-sh/setup-bun@${PIN}
        with:
          bun-version: 1.3.8
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("is not listed");
		expect(result.stderr).toContain("release-toolchain.json");
	});

	it("rejects unpinned cargo llvm coverage tooling", () => {
		const result = runPolicy(`
jobs:
  coverage:
    permissions:
      contents: read
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
      - run: cargo install cargo-llvm-cov --locked
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"cargo-llvm-cov installs must include an exact --version",
		);
	});

	it("rejects unpinned cargo-fuzz installs", () => {
		const result = runPolicy(`
jobs:
  fuzz:
    permissions:
      contents: read
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
      - run: cargo install cargo-fuzz --locked
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"cargo-fuzz installs must include an exact --version",
		);
	});

	it("rejects unapproved @napi-rs/cli installs", () => {
		const result = runPolicy(`
jobs:
  build:
    permissions:
      contents: read
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
      - run: bun add -d @napi-rs/cli@3.2.0
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("@napi-rs/cli 3.2.0 is not listed");
		expect(result.stderr).toContain("release-toolchain.json");
	});

	it("rejects unpinned IWA packaging tools", () => {
		const result = runPolicy(`
jobs:
  iwa:
    runs-on: ubuntu-latest
    steps:
      - run: npm install --global wbn wbn-sign playwright
`);
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"IWA packaging tools must use exact allowlisted versions",
		);
	});

	it("accepts immutable actions and trusted publishing with exact toolchains", () => {
		const result = runPolicy(`
jobs:
  publish:
    permissions:
      contents: read
      id-token: write
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@${PIN}
      - uses: oven-sh/setup-bun@${PIN}
        with:
          bun-version: 1.3.9
      - uses: actions/setup-node@${PIN}
        with:
          node-version: 22.23.1
      - run: npm install --global npm@11.18.0
      - run: npm publish --provenance
`);
		expect(result.status).toBe(0);
		expect(result.stdout).toContain("policy passed");
	});
});
