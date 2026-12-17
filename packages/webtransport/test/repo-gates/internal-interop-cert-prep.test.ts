import { afterEach, describe, expect, it } from "bun:test";
import { ChildProcess, execFileSync } from "node:child_process";
import { generateKeyPairSync, X509Certificate } from "node:crypto";
import {
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import {
	buildInteropIterationState,
	DEFAULT_REQUIRED_COLD_LOOP_COUNT,
	resolveRequiredColdLoopCount,
	runChild,
	superviseChild,
} from "../../../../scripts/run-cold-loop.ts";
import {
	ensureInteropCerts,
	__TESTING__ as INTEROP_TESTING,
	resolvePublishedMaterialPaths,
} from "../../../../tools/interop/prepare-certs.ts";

import { resolveBunExecutable } from "../../../../tools/interop/web-server-env.ts";

it("recognizes the running Windows Bun across case and spaces", () => {
	const running = String.raw`C:\Program Files\Bun\BuN.ExE`;
	expect(resolveBunExecutable(running, "win32")).toBe(running);
});

it("uses the active Bun path for interop certificate preparation on this runner", () => {
	expect(resolveBunExecutable()).toBe(process.execPath);
});

const originalCertDir = process.env.WEBTRANSPORT_INTEROP_CERT_DIR;
const tempRoots: string[] = [];
const trackedPids: number[] = [];

afterEach(() => {
	if (originalCertDir === undefined)
		delete process.env.WEBTRANSPORT_INTEROP_CERT_DIR;
	else process.env.WEBTRANSPORT_INTEROP_CERT_DIR = originalCertDir;
	for (const pid of trackedPids.splice(0)) {
		try {
			process.kill(pid, "SIGKILL");
		} catch {
			// Production cleanup should normally have reaped the descendant.
		}
	}
	for (const root of tempRoots.splice(0)) {
		rmSync(root, { recursive: true, force: true });
	}
});

function makeTempCertDir(): string {
	const certDir = mkdtempSync(join(tmpdir(), "wt-interop-certs-"));
	tempRoots.push(certDir);
	return certDir;
}

function processIsAlive(pid: number): boolean {
	try {
		process.kill(pid, 0);
		return true;
	} catch {
		return false;
	}
}

async function waitForFile(filePath: string): Promise<void> {
	const deadline = performance.now() + 1_000;
	while (!existsSync(filePath) && performance.now() < deadline) {
		await Bun.sleep(20);
	}
	expect(existsSync(filePath)).toBe(true);
}

async function expectPidExit(pid: number): Promise<void> {
	const deadline = performance.now() + 1_500;
	while (processIsAlive(pid) && performance.now() < deadline) {
		await Bun.sleep(20);
	}
	expect(processIsAlive(pid)).toBe(false);
}

describe("interop cert preparation", () => {
	it("rejects a missing child exit event even after termination", async () => {
		const child = new ChildProcess();
		let kills = 0,
			unrefs = 0;
		child.kill = (signal) => {
			expect(signal).toBe("SIGKILL");
			kills++;
			return true;
		};
		child.unref = () => {
			unrefs++;
		};
		await expect(superviseChild("silent fixture", child, 15)).rejects.toThrow(
			"silent fixture timed out after 15ms, exit unconfirmed",
		);
		expect(kills, "fallback termination attempted").toBe(1);
		expect(unrefs).toBe(1);
	});
	it("observes an exit already recorded before listener registration", async () => {
		const child = new ChildProcess();
		Object.defineProperty(child, "exitCode", { value: 0 });
		await expect(
			superviseChild("completed fixture", child, 100),
		).resolves.toBeUndefined();
	});
	it("reaps a genuine descendant when the child exits nonzero", async () => {
		if (process.platform === "win32") return;

		const root = makeTempCertDir();
		const pidFile = join(root, "descendant.pid");
		const descendantSource = "setInterval(() => {}, 1_000);";
		const parentSource = [
			'const { spawn } = require("node:child_process");',
			'const { writeFileSync } = require("node:fs");',
			`const child = spawn(process.execPath, ["-e", ${JSON.stringify(descendantSource)}], { stdio: "ignore" });`,
			`writeFileSync(${JSON.stringify(pidFile)}, String(child.pid));`,
			"child.unref();",
			"process.exit(23);",
		].join("\n");

		await expect(
			runChild(
				"failing child fixture",
				root,
				["-e", parentSource],
				process.env,
				3_000,
			),
		).rejects.toThrow("failing child fixture failed with exit 23 signal none");
		await waitForFile(pidFile);
		const descendantPid = Number.parseInt(readFileSync(pidFile, "utf8"), 10);
		trackedPids.push(descendantPid);
		await expectPidExit(descendantPid);
	});

	it("accepts modern subjectAltName summary output", () => {
		const summary = [
			"subject=CN = localhost",
			"X509v3 Subject Alternative Name:",
			"    DNS:localhost, IP Address:127.0.0.1",
		].join("\n");

		expect(INTEROP_TESTING.isLocalhostCertificateSummary(summary)).toBe(true);
	});

	it("accepts fallback text-mode summary output", () => {
		const summary = [
			"Certificate:",
			"    Subject: CN = localhost",
			"    X509v3 Subject Alternative Name:",
			"        DNS:localhost, IP Address:127.0.0.1",
		].join("\n");

		expect(INTEROP_TESTING.isLocalhostCertificateSummary(summary)).toBe(true);
	});

	it("rejects summaries missing loopback SAN entries", () => {
		const summary = [
			"Subject: CN = localhost",
			"X509v3 Subject Alternative Name:",
			"    DNS:localhost",
		].join("\n");

		expect(INTEROP_TESTING.isLocalhostCertificateSummary(summary)).toBe(false);
	});

	for (const [field, subject, sans] of [
		["subject", "CN=localhost.test", "DNS:localhost, IP Address:127.0.0.1"],
		[
			"issuer only",
			"CN=other\nIssuer: CN=localhost",
			"DNS:localhost, IP Address:127.0.0.1",
		],
		["DNS suffix", "CN=localhost", "DNS:localhost.test, IP Address:127.0.0.1"],
		["IP suffix", "CN=localhost", "DNS:localhost, IP Address:127.0.0.10"],
		["alternate IP syntax", "CN=localhost", "DNS:localhost, IP:127.0.0.11"],
		[
			"other extension",
			"CN=localhost",
			"DNS:localhost\nOther: IP Address:127.0.0.1",
		],
	] as const) {
		it(`rejects a near-match localhost certificate (${field})`, () => {
			expect(
				INTEROP_TESTING.isLocalhostCertificateSummary(
					`subject=${subject}\nX509v3 Subject Alternative Name:\n    ${sans}`,
				),
			).toBe(false);
		});
	}

	it("does not clear a young ownerless prep lock", () => {
		const certDir = makeTempCertDir();
		const lockDir = join(dirname(certDir), `.${basename(certDir)}.lock`);
		mkdirSync(lockDir, { recursive: true });

		expect(INTEROP_TESTING.clearStaleLock(lockDir)).toBe(false);
		expect(existsSync(lockDir)).toBe(true);
	});

	it("publishes a generation through the current marker", () => {
		const certDir = makeTempCertDir();
		const stagedDir = mkdtempSync(join(certDir, ".pending-"));
		writeFileSync(join(stagedDir, "cert.pem"), "fake cert\n", "utf8");
		writeFileSync(join(stagedDir, "key.pem"), "fake key\n", "utf8");

		INTEROP_TESTING.publishAtomically(certDir, stagedDir);

		const currentPath = INTEROP_TESTING.getCurrentGenerationPath(certDir);
		const generation = readFileSync(currentPath, "utf8").trim();
		const material = INTEROP_TESTING.resolvePublishedMaterialPaths(certDir);

		expect(generation).toMatch(/^generation-\d+-\d+-[a-f0-9]+$/);
		expect(material.certPath).toBe(join(certDir, generation, "cert.pem"));
		expect(material.keyPath).toBe(join(certDir, generation, "key.pem"));
		expect(existsSync(material.certPath)).toBe(true);
		expect(existsSync(material.keyPath)).toBe(true);
		expect(readFileSync(material.certPath, "utf8")).toBe("fake cert\n");
		expect(readFileSync(material.keyPath, "utf8")).toBe("fake key\n");
	});

	it("generates named-curve localhost certs atomically", async () => {
		const certDir = makeTempCertDir();
		process.env.WEBTRANSPORT_INTEROP_CERT_DIR = certDir;

		await ensureInteropCerts();

		const currentPath = INTEROP_TESTING.getCurrentGenerationPath(certDir);
		const generation = readFileSync(currentPath, "utf8").trim();
		const material = resolvePublishedMaterialPaths(certDir);
		const keySummary = execFileSync(
			"openssl",
			["pkey", "-in", material.keyPath, "-text", "-noout"],
			{ encoding: "utf8" },
		);

		expect(generation).toMatch(/^generation-\d+-\d+-[a-f0-9]+$/);
		expect(material.certPath).toBe(join(certDir, generation, "cert.pem"));
		expect(keySummary).toMatch(/ASN1 OID: prime256v1|NIST CURVE: P-256/);
		expect(INTEROP_TESTING.hasValidMaterial(certDir)).toBe(true);
	}, 30_000);

	it("rejects a matching-curve key from a different pair and regenerates the pair", async () => {
		const certDir = makeTempCertDir();
		process.env.WEBTRANSPORT_INTEROP_CERT_DIR = certDir;
		await ensureInteropCerts();
		const material = resolvePublishedMaterialPaths(certDir);
		const { privateKey } = generateKeyPairSync("ec", {
			namedCurve: "prime256v1",
		});
		writeFileSync(
			material.keyPath,
			privateKey.export({ format: "pem", type: "pkcs8" }),
		);
		expect(INTEROP_TESTING.hasValidMaterial(certDir)).toBe(false);
		await ensureInteropCerts();
		expect(resolvePublishedMaterialPaths(certDir).certDir).not.toBe(
			material.certDir,
		);
		expect(INTEROP_TESTING.hasValidMaterial(certDir)).toBe(true);
	}, 30000);

	it("rejects a certificate before notBefore, accepting equality", async () => {
		const certDir = makeTempCertDir();
		process.env.WEBTRANSPORT_INTEROP_CERT_DIR = certDir;
		await ensureInteropCerts();
		const { certPath } = resolvePublishedMaterialPaths(certDir);
		const start = Date.parse(
			new X509Certificate(readFileSync(certPath)).validFrom,
		);
		expect(INTEROP_TESTING.hasValidMaterial(certDir, start - 1)).toBe(false);
		expect(INTEROP_TESTING.hasValidMaterial(certDir, start)).toBe(true);
	}, 30000);

	it("defaults release loops to ten iterations and gives interop runs fresh state", () => {
		const runRoot = makeTempCertDir();
		const first = buildInteropIterationState(runRoot, 1);
		const second = buildInteropIterationState(runRoot, 2);

		expect(DEFAULT_REQUIRED_COLD_LOOP_COUNT).toBe(10);
		expect(resolveRequiredColdLoopCount({})).toBe(10);
		expect(
			resolveRequiredColdLoopCount({ WEBTRANSPORT_COLD_LOOP_COUNT: "2" }),
		).toBe(2);
		expect(first.rootDir).not.toBe(second.rootDir);
		expect(first.env.WEBTRANSPORT_INTEROP_CERT_DIR).not.toBe(
			second.env.WEBTRANSPORT_INTEROP_CERT_DIR,
		);
		expect(first.env.WEBTRANSPORT_INTEROP_QUIC_PORT).not.toBe(
			second.env.WEBTRANSPORT_INTEROP_QUIC_PORT,
		);
		expect(first.env.WEBTRANSPORT_INTEROP_HEALTH_PORT).not.toBe(
			second.env.WEBTRANSPORT_INTEROP_HEALTH_PORT,
		);
	});
});

it("reports successful preparation without disclosing paths or certificate material", () => {
	const output = execFileSync(
		process.execPath,
		[join(import.meta.dir, "../../../../tools/interop/prepare-certs.ts")],
		{
			env: { ...process.env, WEBTRANSPORT_INTEROP_CERT_DIR: makeTempCertDir() },
			encoding: "utf8",
			timeout: 10000,
		},
	);
	expect(output.trimEnd()).toBe("prepared interop certs");
}, 15000);
