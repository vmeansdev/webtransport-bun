/** Release evidence lifecycle: evidence and fragment assets the manifest does not record. */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";

import {
	attach,
	cleanupTemp,
	cli,
	FAKE_TOKEN,
	type Fixture,
	makeFixture,
	manifest,
	REPO,
	readyCandidate,
	TAG,
} from "../helpers/release-evidence-setup.ts";

// Lifecycle tests spawn the CLI, git and the fake gh many times; Windows
// runners need far more than the 5 s default.
setDefaultTimeout(60_000);

afterEach(cleanupTemp);

// ---- lifecycle -------------------------------------------------------------

describe("release evidence lifecycle", () => {
	it("verify fails closed on an evidence asset the manifest does not record", () => {
		const fixture = makeFixture();
		readyCandidate(fixture);
		expect(cli(fixture, "verify").status).toBe(0);
		attach(fixture, "evidence-unrecorded-dump-1.json", { env: "anything" });
		const verify = cli(fixture, "verify", "--integrity-only");
		expect(verify.status).toBe(1);
		expect(verify.stderr).toContain(
			"release asset evidence-unrecorded-dump-1.json is not recorded in the manifest",
		);
		// A near-miss name is not a way around it.
		const other = makeFixture();
		readyCandidate(other);
		attach(other, "evidence-Dump.txt", "x");
		const nearMiss = cli(other, "verify", "--integrity-only");
		expect(nearMiss.status).toBe(1);
		expect(nearMiss.stderr).toContain("has an evidence name but is neither");
	});

	describe("fragment verification", () => {
		const fragment = (
			fixture: Fixture,
			extra: Record<string, unknown> = {},
		) => ({
			schemaVersion: 1,
			kind: "release-evidence-fragment",
			repository: REPO,
			commit: fixture.commit,
			tag: TAG,
			entries: [],
			...extra,
		});
		const verifyWith = (name: string, body: (f: Fixture) => unknown) => {
			const fixture = makeFixture();
			readyCandidate(fixture);
			attach(fixture, name, body(fixture));
			return cli(fixture, "verify", "--integrity-only");
		};
		it("accepts a valid empty fragment", () => {
			const ok = verifyWith("release-evidence-fragment-release-1-1.json", (f) =>
				fragment(f),
			);
			expect(ok.status, ok.stderr).toBe(0);
		});
		it("rejects credentials without printing them", () => {
			const credential = verifyWith(
				"release-evidence-fragment-release-2-1.json",
				(f) => ({ ...fragment(f), note: `token ${FAKE_TOKEN}` }),
			);
			expect(credential.status).toBe(1);
			expect(credential.stderr).toContain(
				"fragment release-evidence-fragment-release-2-1.json: privacy scan",
			);
			expect(credential.stderr).not.toContain(FAKE_TOKEN);
		});
		it("rejects a runner path", () => {
			const hostPath = verifyWith(
				"release-evidence-fragment-release-3-1.json",
				(f) => ({ ...fragment(f), tag: "cache:/opt/actions-runner/_work/x/y" }),
			);
			expect(hostPath.status).toBe(1);
			expect(hostPath.stderr).toContain("privacy scan");
		});
		it("rejects another candidate commit", () => {
			const unbound = verifyWith(
				"release-evidence-fragment-release-4-1.json",
				() => fragment({ commit: "e".repeat(40) } as Fixture),
			);
			expect(unbound.status).toBe(1);
			expect(unbound.stderr).toContain("not the candidate");
		});
		it("names the invalid JSON fragment", () => {
			const junk = verifyWith(
				"release-evidence-fragment-release-5-1.json",
				() => "{",
			);
			expect(junk.status).toBe(1);
			expect(junk.stderr).toContain(
				"release-evidence-fragment-release-5-1.json",
			);
		});
		it("rejects entries outside the manifest", () => {
			const extraEntry = verifyWith(
				"release-evidence-fragment-release-6-1.json",
				(f) => {
					const recorded = manifest(f).entries[0] as Record<string, unknown>;
					return fragment(f, {
						entries: [
							{
								...recorded,
								id: "native-local-gates-forged-1",
								asset: `evidence-native-local-gates-forged-1${String(recorded.asset).endsWith(".tar.gz") ? ".tar.gz" : ".json"}`,
							},
						],
					});
				},
			);
			expect(extraEntry.status).toBe(1);
			expect(extraEntry.stderr).toContain(
				"entry native-local-gates-forged-1 is not recorded in the manifest",
			);
		});
	});
});
