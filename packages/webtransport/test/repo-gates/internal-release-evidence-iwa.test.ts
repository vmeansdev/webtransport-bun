import { describe, expect, it } from "bun:test";
import { validateClaimProof } from "../../../../scripts/release-claims.ts";
import { scrubFile } from "../../../../scripts/release-evidence-lib.ts";
import {
	iwaBrowserEvidence,
	publishedIwaEvidence,
} from "../../../../tools/interop/iwa-evidence.mjs";
import {
	iwaEvidence,
	PROJECT_ROOT,
	registered,
} from "../helpers/release-evidence-setup.ts";

const commit = "0123456789abcdef0123456789abcdef01234567";
const chromiumName = "evidence.json";
const betaName = "evidence-chrome-beta.json";
const claim = registered("iwa-direct-sockets");

function legacyRecord(channel: string) {
	const record = iwaEvidence(commit, channel);
	return {
		...record,
		schemaVersion: 1,
		certificateRotation: {
			...record.certificateRotation,
			oldHash: Buffer.alloc(32, 0x81).toString("base64"),
			newHash: Buffer.alloc(32, 0x82).toString("base64"),
		},
	};
}

function problems(...records: [string, unknown][]) {
	return validateClaimProof(claim, {
		commit,
		producerKind: "github-actions",
		members: records.map(([name, value]) => ({
			name,
			data: new TextEncoder().encode(JSON.stringify(value)),
		})),
		root: PROJECT_ROOT,
	});
}

function scrub(record: unknown) {
	const result = scrubFile(
		betaName,
		new TextEncoder().encode(JSON.stringify(record)),
		{
			repoRoots: [],
			redactHostPaths: true,
			forbiddenLiterals: [],
		},
	);
	if (!result.ok) throw new Error(result.problems.join("\n"));
	return JSON.parse(new TextDecoder().decode(result.data));
}

describe("signed IWA browser evidence", () => {
	const chromium = legacyRecord("playwright-chromium");
	const beta = legacyRecord("chrome-beta");
	const pair: [string, unknown][] = [
		[chromiumName, chromium],
		[betaName, beta],
	];

	it("continues to accept a v1 pair with base64 certificate fingerprints", () => {
		expect(problems(...pair)).toEqual([]);
	});

	it("requires Playwright to select each registered browser without an executable override", () => {
		const browserExecutable = "/opt/browser/chrome";
		expect(
			problems(
				[chromiumName, { ...chromium, browserExecutable }],
				[betaName, beta],
			).join("\n"),
		).toContain("browserExecutable");
		expect(
			problems(
				[chromiumName, chromium],
				[betaName, scrub({ ...beta, browserExecutable })],
			).join("\n"),
		).toContain("browserExecutable");
		expect(
			problems(
				[chromiumName, { ...chromium, browserExecutable: undefined }],
				[betaName, { ...beta, browserExecutable: null }],
			),
		).toEqual([]);
	});

	for (const version of [1, 2]) {
		it(`IWA v${version} accepts only missing or null executable metadata on either browser`, () => {
			const c = version === 1 ? chromium : publishedIwaEvidence(chromium);
			const b = version === 1 ? beta : publishedIwaEvidence(beta);
			const records = (left: unknown, right: unknown) =>
				problems(
					[chromiumName, { ...c, browserExecutable: left }],
					[betaName, { ...b, browserExecutable: right }],
				);
			for (const absent of [undefined, null]) {
				expect(
					records(absent, absent),
					"accept missing and null overrides",
				).toEqual([]);
				for (const invalid of ["", false, 0, "/tmp/custom", "[redacted]"]) {
					expect(
						records(invalid, absent).join("\n"),
						"reject Chromium override metadata",
					).toContain("browserExecutable");
					expect(
						records(absent, invalid).join("\n"),
						"reject Beta override metadata",
					).toContain("browserExecutable");
				}
			}
		});
	}

	it("records the executable actually selected for local diagnostics", () => {
		const executablePath = "/opt/browser/chrome";
		expect(iwaBrowserEvidence({})).toEqual({
			browserChannel: "playwright-chromium",
			browserExecutable: null,
		});
		for (const channel of ["chrome-beta", "chrome"])
			expect(iwaBrowserEvidence({ channel })).toEqual({
				browserChannel: channel,
				browserExecutable: null,
			});
		for (const channel of [undefined, "chrome-beta"])
			expect(iwaBrowserEvidence({ channel, executablePath })).toEqual({
				browserChannel: "custom-executable",
				browserExecutable: executablePath,
			});
	});

	it("publishes the bytes of a leading-slash pin intact through host-path redaction", () => {
		const newBytes = Buffer.alloc(32, 0xfd);
		const page = {
			...beta,
			certificateRotation: {
				...beta.certificateRotation,
				newHash: newBytes.toString("base64"),
			},
		};
		expect(page.certificateRotation.newHash.startsWith("/")).toBe(true);
		expect(
			problems([chromiumName, chromium], [betaName, scrub(page)]),
		).not.toEqual([]);

		const published = scrub(publishedIwaEvidence(page));
		expect(published.schemaVersion).toBe(2);
		expect(published.certificateRotation.oldHash).toBe("81".repeat(32));
		expect(published.certificateRotation.newHash).toBe("fd".repeat(32));
		expect(
			problems(
				[chromiumName, publishedIwaEvidence(chromium)],
				[betaName, published],
			),
		).toEqual([]);
	});

	it("requires both filenames and the matching browser channels", () => {
		const invalid: [string, unknown][][] = [
			[[chromiumName, chromium]],
			[[betaName, beta]],
			[
				[chromiumName, chromium],
				[betaName, chromium],
			],
			[
				[chromiumName, beta],
				[betaName, chromium],
			],
			[
				[chromiumName, chromium],
				["other/evidence.json", beta],
			],
			[
				[chromiumName, chromium],
				["evidence-extra.json", beta],
			],
			[...pair, ["evidence-extra.json", beta]],
			[
				[chromiumName, chromium],
				[betaName, { ...beta, browserChannel: "chrome" }],
			],
		];
		for (const records of invalid)
			expect(
				problems(...records),
				records.map(([name]) => name).join(", "),
			).not.toEqual([]);
	});

	it("requires the candidate commit and the same signed bundle in both records", () => {
		for (const fields of [
			{ sourceCommit: "f".repeat(40) },
			{ signedBundleSha256: undefined },
			{ signedBundleSha256: "ab".repeat(31) },
			{ signedBundleSha256: "ab".repeat(32) },
		]) {
			expect(
				problems([chromiumName, chromium], [betaName, { ...beta, ...fields }]),
				JSON.stringify(fields),
			).not.toEqual([]);
		}
	});

	it("rejects fingerprints with missing bytes and equal certificate digests", () => {
		const { oldHash } = beta.certificateRotation;
		for (const fields of [
			{ oldHash: undefined },
			{ newHash: Buffer.alloc(31, 0x82).toString("base64") },
			{ oldHash: Buffer.alloc(33, 0x81).toString("base64") },
			{ newHash: oldHash },
			// A permissive base64 decoder ignores the low two bits before the '='.
			{ newHash: oldHash.slice(0, -2) + "F=" },
		]) {
			const certificateRotation = { ...beta.certificateRotation, ...fields };
			const record = { ...beta, certificateRotation };
			expect(
				problems([chromiumName, chromium], [betaName, record]),
				JSON.stringify(fields),
			).not.toEqual([]);
			expect(() => publishedIwaEvidence(record)).toThrow();
		}
	});

	it("requires 32-byte lowercase hex fingerprints in a v2 record", () => {
		const record = iwaEvidence(commit, "chrome-beta");
		for (const fields of [
			{ oldHash: "ab".repeat(31) },
			{ newHash: "cd".repeat(33) },
			{ newHash: "AB".repeat(32) },
			{ newHash: record.certificateRotation.oldHash },
			{ oldHash: beta.certificateRotation.oldHash },
			{ newHash: beta.certificateRotation.newHash },
		]) {
			const certificateRotation = { ...record.certificateRotation, ...fields };
			expect(
				problems(
					[chromiumName, chromium],
					[betaName, { ...record, certificateRotation }],
				),
				JSON.stringify(fields),
			).not.toEqual([]);
		}
	});
});
