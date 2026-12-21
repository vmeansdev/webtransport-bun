/**
 * Release evidence lifecycle (scripts/release-evidence.ts and
 * scripts/promote-release-status.ts), fully offline: every run uses a
 * throwaway git repository and a fake `gh` (helpers/release-evidence-fake-gh.ts)
 * whose releases and run artifacts are local directories. Evidence payloads
 * follow the real producers' formats.
 */
import { afterEach, describe, expect, it, setDefaultTimeout } from "bun:test";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { gunzipSync, gzipSync } from "node:zlib";
import {
	type RegisteredClaim,
	validateClaimProof,
} from "../../../../scripts/release-claims.ts";
import {
	createTar,
	createTarGz,
	readTarGz,
	scrubFile,
	validateManifest,
} from "../../../../scripts/release-evidence-lib.ts";
import {
	distTagFor,
	stampedVersion,
} from "../../../../scripts/stamp-version-from-tag.ts";
import {
	unsafeStringReason,
	unsafeTextLineReason,
} from "../../../../tools/interop/evidence-privacy.ts";

import {
	cleanupTemp,
	FAKE_TOKEN,
	iwaEvidencePair,
	nativeGates,
	PROJECT_ROOT,
	playwrightReport,
	REPO,
	registered,
	TAG,
} from "../helpers/release-evidence-setup.ts";

// Lifecycle tests spawn the CLI, git and the fake gh many times; Windows
// runners need far more than the 5 s default.
setDefaultTimeout(60_000);

afterEach(cleanupTemp);

// ---- privacy ---------------------------------------------------------------

describe("release evidence privacy scrubbing", () => {
	it("finds absolute paths after any non-path boundary, never in URLs", () => {
		const leaks = [
			// The reviewer's values.
			"cache:C:\\Users\\alice\\secrets\\dump.json",
			"cache:/opt/actions-runner/_work/repo/file.json",
			"x=/opt/actions-runner/_work/repo/file.json",
			"(/home/runner/work/repo/file.json)",
			// Drive, UNC and POSIX paths behind other boundaries.
			"saved to D:/a/webtransport-bun/out.json",
			"log[C:\\actions\\_work\\x]",
			"share \\\\build-host\\drop\\x.json",
			"see:\\\\build-host\\drop",
			"key=c:\\ProgramData\\x",
			"'/srv/runner/work/x'",
			"→/builds/group/project/x",
			"|/workspace/build/out.log",
			"file:///etc/ssl/private/key.pem",
			"FILE://host/share/x",
		];
		for (const value of leaks) {
			expect(unsafeStringReason(value), value).toBeDefined();
			expect(unsafeTextLineReason(value), value).toBeDefined();
			expect(
				scrubFile(
					"review.json",
					new TextEncoder().encode(JSON.stringify({ notes: value })),
					{ repoRoots: [], redactHostPaths: false, forbiddenLiterals: [] },
				).ok,
				value,
			).toBe(false);
		}
		const clean = [
			"https://github.com/example/webtransport-bun/actions/runs/1",
			"http://127.0.0.1:4433/cert-hash/x",
			"wss://example.test/a/b",
			"git+ssh://example.test/a/b",
			"<repo>/tools/interop/tests/fault-matrix.spec.ts:78:31",
			"and/or exec/s: 21845 corp: 40/3Kb",
			"ratio 1:2/3 at 10:30/day",
			"/cert-hash",
			"target/x86_64-unknown-linux-gnu/release/h3_frame",
		];
		for (const value of clean)
			expect(unsafeStringReason(value), value).toBeUndefined();
	});

	const options = {
		repoRoots: ["/work/checkout"],
		redactHostPaths: false,
		forbiddenLiterals: ["octocat-login"],
	};
	const encode = (value: unknown) =>
		new TextEncoder().encode(
			typeof value === "string" ? value : JSON.stringify(value),
		);
	const b64 = (text: string | Uint8Array) =>
		Buffer.from(text).toString("base64");

	it("reroots the checkout and accepts otherwise clean evidence", () => {
		const result = scrubFile(
			"a.json",
			encode({ log: "/work/checkout/target/x.json", ok: true }),
			options,
		);
		expect(result.ok).toBe(true);
		if (result.ok)
			expect(
				JSON.parse(new TextDecoder().decode(result.data)),
				"checkout path and siblings",
			).toEqual({ log: "<repo>/target/x.json", ok: true });
	});

	const refused: [string, string, unknown][] = [
		["a literal token", "token.json", { note: `token ${FAKE_TOKEN}` }],
		[
			"a credential env dump",
			"env.json",
			{ env: { HOME: "/srv/x", GITHUB_TOKEN: "x" } },
		],
		["a home path", "path.json", { cwd: "/Users/someone/project" }],
		["an exported token", "log.txt", "ok\nexport LOKALISE_API_TOKEN=abc\n"],
		["a PATH assignment", "log2.txt", "PATH=/usr/bin\n"],
		["a temp path", "log3.txt", "wrote /var/folders/ab/T/out.json\n"],
		["the operator login", "who.txt", "run by octocat-login on a laptop\n"],
		[
			"a runner name in JSON",
			"runner.json",
			{ env: { RUNNER_NAME: "internal-host-17" } },
		],
		["HOSTNAME in a log", "host.log", "HOSTNAME=build-box-3\n"],
		["USER and LOGNAME", "user.json", { USER: "x", LOGNAME: "y" }],
		[
			"an environment dump by structure",
			"dump.json",
			{ vars: { FOO_BAR: "1", BAZ_QUX: "2", ABC_DEF: "3" } },
		],
		[
			"an env dump by structure in text",
			"dump.log",
			"FOO_BAR=1\nBAZ_QUX=2\nABC_DEF=3\n",
		],
		[
			"a base64 token",
			"b64.json",
			{ log_b64: b64(`LOKALISE_API_TOKEN=${FAKE_TOKEN}`) },
		],
		[
			"a base64 env dump",
			"b64env.json",
			{ blob: b64("HOME=/home/runner\nUSER=runner\n") },
		],
		[
			"a base64url host path",
			"b64url.log",
			`data ${b64("C:\\Users\\someone\\x").replaceAll("+", "-").replaceAll("/", "_")}\n`,
		],
		[
			"a gzip+base64 env dump",
			"gz.json",
			{ gz: b64(gzipSync("GITHUB_TOKEN=abc\nRUNNER_NAME=host-9\n")) },
		],
		[
			"a hex-encoded path",
			"hex.json",
			{ hex: Buffer.from("/Users/someone/secret/file").toString("hex") },
		],
		[
			"a percent-encoded path",
			"pct.log",
			"url=%2FUsers%2Fsomeone%2Fprivate%2Ffile\n",
		],
		[
			"a base64 login",
			"b64who.json",
			{ who: b64("octocat-login@laptop.local") },
		],
		["a property name that is a token", "key.json", { [FAKE_TOKEN]: 1 }],
		[
			"newline-wrapped base64 of a token",
			"wrapped.log",
			`${(b64(`LOKALISE_API_TOKEN=${FAKE_TOKEN}`).match(/.{1,12}/g) ?? []).join("\n")}\n`,
		],
		[
			"space-chunked base64 (the reviewer's payload)",
			"chunked.json",
			{ note: "TE9LQUxJ U0VfQVBJ X1RPS0VO PXNlY3Jl dA==" },
		],
		[
			"base64 chunks split across array elements",
			"split.json",
			{ parts: b64(`GITHUB_TOKEN=${FAKE_TOKEN}`).match(/.{1,8}/g) ?? [] },
		],
		[
			"base64 behind unrelated words",
			"prefixed.log",
			`see attachment xyz ${b64("HOME=/home/runner")} end\n`,
		],
		[
			"a base64 tar.gz carrying an env line",
			"tgz.json",
			{
				bundle: b64(
					createTarGz([
						{
							name: "x/env.txt",
							data: new TextEncoder().encode(
								`LOKALISE_API_TOKEN=${FAKE_TOKEN}\n`,
							),
						},
					]),
				),
			},
		],
		[
			"a base64 zip",
			"zip.json",
			{
				blob: b64(
					Buffer.concat([
						Buffer.from([0x50, 0x4b, 0x03, 0x04]),
						Buffer.alloc(40, 7),
					]),
				),
			},
		],
		[
			"a token under five layers of base64",
			"deep.json",
			{
				x: [1, 2, 3, 4, 5].reduce(
					(acc) => b64(acc),
					`GITHUB_TOKEN=${FAKE_TOKEN}`,
				),
			},
		],
		[
			"benign text under six layers of base64 (fail closed)",
			"deeper.json",
			{
				x: [1, 2, 3, 4, 5, 6].reduce(
					(acc) => b64(acc),
					"just an ordinary sentence of text",
				),
			},
		],
		[
			"an escaped-newline-wrapped token",
			"escaped.log",
			`${(b64(`GITHUB_TOKEN=${FAKE_TOKEN}`).match(/.{1,10}/g) ?? []).join("\\n")}\n`,
		],
	];
	for (const [label, name, body] of refused) {
		it(`refuses ${label} without echoing it`, () => {
			const result = scrubFile(name, encode(body), options);
			expect(result.ok).toBe(false);
			if (!result.ok) {
				// Only fixed reasons and known fixture locations may reach the operator.
				expect(
					result.problems.length,
					"nonempty privacy diagnostic",
				).toBeGreaterThan(0);
				for (const problem of result.problems) {
					expect(problem.startsWith(name), "diagnostic file").toBe(true);
					const [location, reason, ...extra] = problem
						.slice(name.length)
						.split(": ");
					expect(extra, "no appended private text").toEqual([]);
					expect(location, "safe diagnostic location").toMatch(
						/^(?:|:[12]|\/(?:note|env\/(?:HOME|GITHUB_TOKEN|RUNNER_NAME)|cwd|USER|LOGNAME|vars|log_b64|blob|gz|hex|who|bundle|x| \(property name\)| \(strings joined\)))$/,
					);
					expect(reason, "privacy reason must not echo input").toMatch(
						/^(?:contains a forbidden identifier \(operator login or hostname\)|property name is a credential-shaped value|credential-shaped property name|(?:encoded payload hides )?(?:credential-shaped value|absolute host path|environment dump|home or temporary directory path|embedded Windows drive or UNC path|forbidden identifier|an archive that cannot be scanned|encoded content nested too deep to scan))$/,
					);
				}
				const text = result.problems.join("\n");
				expect(text).not.toContain(FAKE_TOKEN);
				expect(text).not.toContain("someone");
				expect(text).not.toContain("octocat-login");
				expect(text).not.toContain("internal-host-17");
			}
		});
	}

	it("still refuses encoded credentials when host paths are redacted", () => {
		const redact = { ...options, redactHostPaths: true };
		expect(
			scrubFile("a.json", encode({ b: b64(`x ${FAKE_TOKEN}`) }), redact).ok,
		).toBe(false);
	});

	it("accepts hashes, commits, runtime knobs and opaque base64", () => {
		const result = scrubFile(
			"ok.json",
			encode({
				sha: createHash("sha256").update("x").digest("hex"),
				commit: "0123456789abcdef0123456789abcdef01234567",
				pin: "p3Lq8Wc0zZ1Hn5uR2o7yJx4tKbV9mA6sGdEfIhUjNkM=",
				identity: "browser-iwa-direct-sockets",
				env: {
					WEBTRANSPORT_INTEROP_HOST: "127.0.0.1",
					WT_IDLE_TIMEOUT_MS: "1000",
					WEBTRANSPORT_DATAGRAM_BATCH: "4",
				},
			}),
			options,
		);
		expect(result.ok, result.ok ? "" : result.problems.join("; ")).toBe(true);
	});

	it("redacts foreign host paths on request", () => {
		const redact = { ...options, redactHostPaths: true };
		const json = scrubFile(
			"a.json",
			encode({ cwd: "/opt/hostedtoolcache/bun/bin", ok: true }),
			redact,
		);
		expect(json.ok).toBe(true);
		if (json.ok) {
			// Parsing alone would hide a leaked path under a duplicate key.
			const raw = new TextDecoder().decode(json.data);
			expect(raw, "no host path in raw evidence").not.toContain(
				"hostedtoolcache",
			);
			expect(JSON.parse(raw), "redaction preserves structure").toEqual({
				cwd: "[redacted-host-path]",
				ok: true,
			});
		}
	});

	it("refuses binary files it cannot scan", () => {
		expect(scrubFile("corpus.txt", encode("abc"), options).ok).toBe(true);
		expect(
			scrubFile("corpus.txt", new Uint8Array([97, 0, 99]), options),
			"NUL under text filename",
		).toEqual({
			ok: false,
			problems: ["corpus.txt: binary file cannot be privacy-scanned"],
		});
		expect(scrubFile("corpus.bin", new Uint8Array([1, 0, 2]), options).ok).toBe(
			false,
		);
	});
});

// ---- bundles ---------------------------------------------------------------

describe("release evidence bundles", () => {
	const members = [
		{ name: "b/second.txt", data: new TextEncoder().encode("two\n") },
		{ name: "a/first.json", data: new TextEncoder().encode("{}\n") },
	];

	it("writes deterministic bundles that read back exactly", () => {
		const first = createTarGz(members);
		const second = createTarGz([...members].reverse());
		expect(Buffer.from(first).equals(Buffer.from(second))).toBe(true);
		expect(Buffer.from(first).readUInt32LE(4), "gzip mtime").toBe(0);
		const tar = gunzipSync(first);
		for (const offset of [0, 1024])
			expect(
				tar.toString("ascii", offset + 136, offset + 147),
				"fixed tar timestamp",
			).toBe("00000000000");
		const read = readTarGz(first);
		expect(read.map((m) => m.name)).toEqual(["a/first.json", "b/second.txt"]);
		expect(read.map((m) => Array.from(m.data))).toEqual([
			[123, 125, 10],
			[116, 119, 111, 10],
		]);
		expect(() =>
			createTarGz([{ name: "../escape", data: new Uint8Array([1]) }]),
		).toThrow("unsafe bundle member name");
	});

	const hidden = new TextEncoder().encode(`GITHUB_TOKEN=${FAKE_TOKEN}\n`);
	const crafted: [string, () => Uint8Array][] = [
		[
			"bytes after the gzip stream",
			() => Buffer.concat([createTarGz(members), hidden]),
		],
		[
			"a second gzip member",
			() => Buffer.concat([createTarGz(members), gzipSync(hidden)]),
		],
		[
			"data after the end-of-archive marker",
			() => gzipSync(Buffer.concat([createTar(members), hidden])),
		],
		[
			"an extra member after the end-of-archive marker",
			() =>
				gzipSync(
					Buffer.concat([
						createTar(members),
						createTar([{ name: "z/leak.txt", data: hidden }]),
					]),
				),
		],
		[
			"a missing end-of-archive marker",
			() => {
				const tar = createTar(members);
				return gzipSync(tar.subarray(0, tar.length - 1024));
			},
		],
		[
			"data hidden in member padding",
			() => {
				const tar = Buffer.from(createTar(members));
				tar.write("LEAK", 512 + 8); // inside the first member's padding
				return gzipSync(tar);
			},
		],
		[
			"a gzip header carrying a file name",
			() => {
				const gz = Buffer.from(createTarGz(members));
				const named = Buffer.concat([
					gz.subarray(0, 10),
					Buffer.from("leak\0"),
					gz.subarray(10),
				]);
				named[3] = 0x08; // FNAME
				return named;
			},
		],
	];
	for (const [label, build] of crafted) {
		it(`rejects a bundle with ${label}`, () => {
			const malformed = build();
			expect(() => readTarGz(malformed)).toThrow();
		});
	}
});

// ---- manifest + registry contract -----------------------------------------

describe("manifest and claim registry contract", () => {
	it("keeps the JSON schema and the validator in step", () => {
		const schema = JSON.parse(
			readFileSync(
				join(PROJECT_ROOT, "docs", "release-evidence-manifest.schema.json"),
				"utf8",
			),
		);
		expect(schema.required).toEqual([
			"schemaVersion",
			"repository",
			"packageVersion",
			"candidate",
			"claimRegistrySha256",
			"promotion",
			"entries",
		]);
		expect(schema.$defs.entry.required).toEqual([
			"id",
			"claimIds",
			"asset",
			"size",
			"sha256",
			"commit",
			"status",
			"producer",
			"createdAt",
			"files",
		]);
		// The schema expresses the bound/unbound coupling.
		const [binding] = schema.allOf;
		expect(binding.if.properties.candidate.properties.commit).toEqual({
			type: "null",
		});
		expect(binding.then.properties).toEqual({
			candidate: { properties: { tag: { type: "null" } } },
			packageVersion: { type: "null" },
			claimRegistrySha256: { type: "null" },
			promotion: { type: "null" },
			entries: { maxItems: 0 },
		});
		expect(binding.else.properties).toEqual({
			candidate: { properties: { tag: { type: "string" } } },
			packageVersion: { type: "string" },
			claimRegistrySha256: { type: "string" },
		});
		const committed = JSON.parse(
			readFileSync(
				join(PROJECT_ROOT, "docs", "release-evidence-manifest.json"),
				"utf8",
			),
		);
		expect(validateManifest(committed)).toEqual([]);
		const commit = "a".repeat(40);
		const sha256 = "b".repeat(64);
		const entry = {
			id: "review",
			claimIds: ["auto-review-zero-p0-p4"],
			asset: "evidence-review.json",
			size: 2,
			sha256,
			commit,
			status: "passed",
			producer: { kind: "local", description: "review" },
			createdAt: "2026-10-29T10:06:00.000Z",
			files: [{ name: "review.json", size: 2, sha256 }],
		};
		const bound = {
			...committed,
			candidate: { commit, tag: TAG },
			packageVersion: "1.0.0",
			claimRegistrySha256: sha256,
			promotion: null,
			entries: [entry],
		};
		expect(validateManifest(bound), "complete bound entry").toEqual([]);
		const { files: _files, ...missingFiles } = entry;
		expect(
			validateManifest({ ...bound, entries: [missingFiles] }),
			"missing bound file inventory",
		).toContain("manifest.entries[0]: missing property files");
		expect(
			validateManifest({ ...bound, entries: [{ ...entry, files: [] }] }),
			"empty bound file inventory",
		).toEqual(["manifest.entries[0].files: must list at least one file"]);
		expect(
			validateManifest({ ...committed, entries: [{ id: "x" }] }).length,
		).toBeGreaterThan(0);
		expect(
			validateManifest({
				...bound,
				packageVersion: null,
				candidate: { commit: "a".repeat(40), tag: TAG },
			}).join("\n"),
		).toContain("packageVersion");
	});

	it("stamps the published version from the tag", () => {
		expect(stampedVersion("v1.0.0-rc.2", "1.0.0")).toBe("1.0.0-rc.2");
		expect(stampedVersion("v1.0.0", "1.0.0")).toBe("1.0.0");
		expect(distTagFor("1.0.0-rc.2")).toBe("next");
		expect(distTagFor("1.0.0")).toBe("latest");
		for (const [tag, committed] of [
			["v1.0.1", "1.0.0"],
			["v1.0.0-", "1.0.0"],
			["v1.0.0rc1", "1.0.0"],
			["1.0.0", "1.0.0"],
			["v1.0.0-rc.2", "1.0.0-rc.1"],
		] as const)
			expect(() => stampedVersion(tag, committed)).toThrow();
	});

	it("binds the published identity to the stamped version", () => {
		const commit = "0123456789abcdef0123456789abcdef01234567";
		const identity = (tag: string, packageVersion: string) => ({
			name: "candidate-identity.json",
			data: new TextEncoder().encode(
				JSON.stringify({
					schemaVersion: 1,
					repository: REPO,
					workflowPath: ".github/workflows/release.yml",
					releaseRunId: 5,
					releaseRunAttempt: 1,
					candidateCommit: commit,
					tag,
					packageVersion,
					tarball: "webtransport-1.0.0-rc.2.tgz",
					tarballSha256: "a".repeat(64),
				}),
			),
		});
		const claim: RegisteredClaim = {
			id: "package-artifact",
			surface: "release",
			gaRequired: true,
			proof: {
				kind: "npm-publish-identity",
				files: [
					{ match: "candidate-identity.json", schema: "npm-publish-identity" },
				],
			},
		};
		const producer = {
			kind: "github-actions" as const,
			repository: REPO,
			workflow: "release",
			workflowPath: ".github/workflows/release.yml",
			runId: 5,
			runAttempt: 1,
			url: `https://github.com/${REPO}/actions/runs/5`,
			headSha: commit,
			artifact: {
				id: 123,
				name: "npm-publish-input-1",
				digest: `sha256:${"d".repeat(64)}`,
			},
		};
		const ctx = (member: { name: string; data: Uint8Array }) => ({
			commit,
			producer,
			tag: TAG,
			producerKind: "github-actions" as const,
			members: [member],
			root: PROJECT_ROOT,
		});
		expect(
			validateClaimProof(claim, ctx(identity("v1.0.0-rc.2", "1.0.0-rc.2"))),
		).toEqual([]);
		expect(
			validateClaimProof(claim, ctx(identity("v1.0.0-rc.2", "1.0.0"))).join(
				"\n",
			),
		).toContain("stamped from its tag");
		const matching = ctx(identity(TAG, TAG.slice(1)));
		const check = (patch: Partial<typeof producer>) =>
			validateClaimProof(claim, {
				...matching,
				producer: { ...producer, ...patch },
			}).join("\n");
		expect(
			validateClaimProof(
				claim,
				ctx(identity("v1.0.0-rc.3", "1.0.0-rc.3")),
			).join("\n"),
			"identity cannot select its own tag",
		).toContain("tag does not match the candidate");
		expect(
			check({ repository: "another/repo" }),
			"release source repository must match",
		).toContain("repository mismatch");
		expect(check({ runId: 6 }), "release run must match").toContain(
			"release run mismatch",
		);
		expect(
			check({
				runAttempt: 2,
				artifact: { ...producer.artifact, name: "npm-publish-input-2" },
			}),
			"release attempt must match",
		).toContain("release attempt mismatch");
		expect(
			check({
				artifact: { ...producer.artifact, name: "npm-publish-input-2" },
			}),
			"artifact suffix must match release attempt",
		).toContain("artifact attempt mismatch");
	});

	it("pins every release-status claim in the committed registry", () => {
		const registry = JSON.parse(
			readFileSync(join(PROJECT_ROOT, "docs", "release-claims.json"), "utf8"),
		) as { claims: { id: string; gaRequired: boolean }[] };
		const status = JSON.parse(
			readFileSync(join(PROJECT_ROOT, "docs", "release-status.json"), "utf8"),
		) as { claims: { id: string; gaRequired: boolean }[] };
		expect(status.claims.map((c) => [c.id, c.gaRequired])).toEqual(
			registry.claims.map((c) => [c.id, c.gaRequired]),
		);
	});

	it("refuses passed evidence without positive proof", () => {
		const commit = "0123456789abcdef0123456789abcdef01234567";
		const ctx = (
			members: { name: string; data: Uint8Array }[],
			producerKind: "local" | "github-actions" = "local",
		) => ({ commit, producerKind, members, root: PROJECT_ROOT });
		const json = (name: string, value: unknown) => ({
			name,
			data: new TextEncoder().encode(JSON.stringify(value)),
		});
		const native = registered("native-local-gates");
		const iwa = registered("iwa-direct-sockets");
		const iwaMembers = (sha: string) =>
			Object.entries(iwaEvidencePair(sha)).map(([name, value]) =>
				json(name, value),
			);
		const interop = registered("chromium-native-interop");
		const actions = (files: Record<string, unknown>) =>
			ctx(
				Object.entries(files).map(([name, value]) => json(name, value)),
				"github-actions",
			);
		const gates = nativeGates(commit);
		expect(
			validateClaimProof(native, actions(gates)),
			"valid native command bundle",
		).toEqual([]);
		const cargo = "commands/cargo-test-Linux.json";
		expect(
			validateClaimProof(native, actions({ ...gates, [cargo]: {} })),
			"empty registered command",
		).toContain(cargo + "/: missing field kind");
		expect(
			validateClaimProof(
				native,
				ctx(
					[{ name: "log.txt", data: new TextEncoder().encode("all good\n") }],
					"github-actions",
				),
			),
			"text is not command proof",
		).toEqual(["log.txt: not a file this proof kind may contain (refused)"]);
		const pair = iwaEvidencePair(commit);
		expect(
			validateClaimProof(
				iwa,
				actions({
					...pair,
					"evidence.json": { sourceCommit: commit, status: "passed" },
				}),
			),
			"status alone cannot prove IWA",
		).toContain("evidence.json/: missing field executionIdentity");
		for (const name of [
			"evidence.json",
			"evidence-chrome-beta.json",
		] as const) {
			const altered = (patch: object) =>
				actions({ ...pair, [name]: { ...pair[name], ...patch } });
			expect(
				validateClaimProof(iwa, altered({ sourceCommit: "f".repeat(40) })),
				"independent IWA commit " + name,
			).toEqual([name + ": sourceCommit is not the candidate"]);
			expect(
				validateClaimProof(iwa, altered({ directSockets: false })),
				"independent IWA socket check " + name,
			).toEqual([name + ": Direct Sockets was not exercised"]);
		}
		// Real-format proof, but from the wrong commit.
		expect(
			validateClaimProof(
				iwa,
				ctx(iwaMembers("f".repeat(40)), "github-actions"),
			).join("\n"),
		).toContain("sourceCommit");
		// IWA proof is tool output: only a fetched iwa.yml artifact counts.
		expect(
			validateClaimProof(iwa, ctx(iwaMembers(commit))).join("\n"),
		).toContain("GitHub Actions run");
		expect(
			validateClaimProof(iwa, ctx(iwaMembers(commit), "github-actions")),
		).toEqual([]);
		// A Playwright report carries no commit: only an Actions run binds it.
		expect(
			validateClaimProof(
				interop,
				ctx([json("r.json", playwrightReport())]),
			).join("\n"),
		).toContain("GitHub Actions run");
		expect(
			validateClaimProof(
				interop,
				ctx([json("r.json", playwrightReport())], "github-actions"),
			),
		).toEqual([]);
		for (const fault of ["empty", "skip", "failed", "duplicate", "inflated"]) {
			const report = playwrightReport();
			const spec = report.suites[0]!.suites[0]!.specs[0]!;
			const test = spec.tests[0]!;
			if (fault === "empty") spec.tests.length = 0;
			if (fault === "skip") test.results[0]!.status = "skipped";
			if (fault === "failed") test.results[0]!.status = "failed";
			if (fault === "duplicate") {
				spec.tests.push(test);
				report.stats.expected++;
			}
			if (fault === "inflated") report.stats.expected++;
			expect(
				validateClaimProof(
					interop,
					ctx([json("r.json", report)], "github-actions"),
				).length,
			).toBeGreaterThan(0);
		}
		const empty = playwrightReport();
		empty.suites.length = 0;
		empty.stats.expected = 0;
		empty.stats.skipped = 0;
		expect(
			validateClaimProof(interop, actions({ "r.json": empty })).join("\n"),
			"empty report requires positive expected count",
		).toContain("r.json: stats.expected must be at least");
		const zero = {
			...playwrightReport(),
			stats: { expected: 0, unexpected: 0, flaky: 0, skipped: 3 },
		};
		expect(
			validateClaimProof(interop, ctx([json("r.json", zero)], "github-actions"))
				.length,
		).toBeGreaterThan(0);
		// Command records must actually run the gate's commands.
		const partial = [
			json(
				"commands/cargo-test-Linux.json",
				nativeGates(commit)["commands/cargo-test-Linux.json"],
			),
		];
		expect(
			validateClaimProof(native, ctx(partial, "github-actions")).join("\n"),
		).toContain("scripts/test-parallel.ts");
		// ...and command records are tool output: never accepted from --local.
		expect(validateClaimProof(native, ctx(partial)).join("\n")).toContain(
			"GitHub Actions run",
		);
	});
});
