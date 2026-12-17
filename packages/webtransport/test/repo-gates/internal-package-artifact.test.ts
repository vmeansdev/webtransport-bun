import { afterEach, expect, setDefaultTimeout, test } from "bun:test";
import { spawn } from "node:child_process";
import {
	chmodSync,
	existsSync,
	mkdirSync,
	mkdtempSync,
	readFileSync,
	realpathSync,
	rmSync,
	writeFileSync,
} from "node:fs";
import { rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { envInteger } from "../../../../scripts/packaging/package-artifact/process-env.ts";
import {
	createTarGz,
	readTarGz,
} from "../../../../scripts/release-evidence/lib/bundle.ts";
import * as packageArtifact from "../../../../scripts/test-package-artifact.ts";

const { runBoundedWindowsTreeKill } = packageArtifact;

type PackageCommandRunner = (
	command: string,
	args: string[],
	options: {
		cwd: string;
		killGraceMs?: number;
		label: string;
		platform?: NodeJS.Platform;
		timeoutMs: number;
		treeKillTimeoutMs?: number;
		windowsTreeKillCommand?: string;
	},
) => Promise<string>;

const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
const tempRoots: string[] = [];
const trackedPidFiles: string[] = [];
const trackedPids: number[] = [];

setDefaultTimeout(15_000);

async function timedFixturePhase<T>(
	phase: string,
	run: () => Promise<T>,
	expectedMissingExport = false,
): Promise<T> {
	const started = performance.now();
	try {
		return await run();
	} catch (error) {
		const expected =
			expectedMissingExport &&
			error instanceof Error &&
			error.message.includes("fixture import exited with code 1") &&
			error.message.includes("ERR_MODULE_NOT_FOUND");
		if (process.platform === "win32" && !expected)
			console.error(
				`package fixture ${phase} failed after ${Math.round(performance.now() - started)}ms`,
			);
		throw error;
	}
}

function resolveWindowsNpmCli(node: string | null | undefined): string {
	if (!node || basename(node).toLowerCase() !== "node.exe")
		throw new Error("Windows node.exe installation not found");
	const npmDir = join(dirname(node), "node_modules", "npm");
	const manifest = JSON.parse(
		readFileSync(join(npmDir, "package.json"), "utf8"),
	) as {
		name?: unknown;
		bin?: { npm?: unknown };
	};
	if (manifest.name !== "npm" || manifest.bin?.npm !== "bin/npm-cli.js")
		throw new Error("Windows npm CLI manifest does not match");
	const cli = join(npmDir, "bin", "npm-cli.js");
	if (!existsSync(cli)) throw new Error("Windows npm CLI not found");
	return cli;
}

async function captureWithinBudget<T>(promise: Promise<T>): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			promise,
			new Promise<never>((_, reject) => {
				timer = setTimeout(
					() => reject(Error("capture watchdog expired")),
					3000,
				);
			}),
		]);
	} finally {
		if (timer !== undefined) clearTimeout(timer);
	}
}

test("package capture preserves failed command outcome", async () => {
	const failure = await capturedError(
		captureWithinBudget(
			packageArtifact.runPackageCommand(
				process.execPath,
				["-e", "process.exit(7)"],
				{
					timeoutMs: 2000,
					killGraceMs: 100,
					treeKillTimeoutMs: 400,
					label: "fixture child",
					captureIO: {
						read() {
							throw Error("injected capture");
						},
						remove(path) {
							rmSync(path, { recursive: true, force: true });
							throw Error("injected removal");
						},
					},
				},
			),
		),
	);
	expect(failure?.message, "primary exit survives capture failure").toContain(
		"fixture child exited with code 7",
	);
	expect(failure?.message).toContain("injected capture");
	expect(failure?.message).toContain("injected removal");
});

test("package capture bounds stalled reads and removal", async () => {
	for (const mode of ["read", "remove"]) {
		const failure = await capturedError(
			captureWithinBudget(
				packageArtifact.runPackageCommand(
					process.execPath,
					["-e", "process.exit(0)"],
					{
						timeoutMs: 2000,
						killGraceMs: 100,
						treeKillTimeoutMs: 400,
						captureIO: {
							read() {
								return mode === "read"
									? new Promise<string>(() => {})
									: Promise.resolve("");
							},
							async remove(path) {
								await rm(path, { recursive: true, force: true });
								if (mode === "remove") await new Promise<void>(() => {});
							},
						},
					},
				),
			),
		);
		expect(
			failure?.message,
			"stalled capture settles with its own deadline",
		).toContain(
			mode === "read"
				? "stdout capture timed out"
				: "capture removal timed out",
		);
	}
});

test("package lifecycle observers cannot change command outcomes", async () => {
	for (const [command, args, expected] of [
		["/no/such/executable", [], "failed to start"],
		[process.execPath, ["-e", "process.exit(7)"], "exited with code 7"],
		[process.execPath, ["-e", "setInterval(()=>{},1000)"], "timed out"],
	] as const) {
		const failure = await capturedError(
			captureWithinBudget(
				packageArtifact.runPackageCommand(command, [...args], {
					timeoutMs: 200,
					killGraceMs: 100,
					treeKillTimeoutMs: 400,
					onLifecycle() {
						throw Error("observer failure");
					},
				}),
			),
		);
		expect(failure?.message, "observer preserves command outcome").toContain(
			expected,
		);
	}
});

function resolveLinuxNpmCli(npm: string | null | undefined): string {
	if (!npm) throw new Error("Linux npm executable not found");
	const cli = realpathSync(npm);
	if (basename(cli) !== "npm-cli.js" || basename(dirname(cli)) !== "bin")
		throw new Error("Unsupported Linux npm layout");
	const manifest = JSON.parse(
		readFileSync(join(dirname(dirname(cli)), "package.json"), "utf8"),
	) as { name?: unknown; bin?: { npm?: unknown } };
	if (manifest.name !== "npm" || manifest.bin?.npm !== "bin/npm-cli.js")
		throw new Error("Linux npm CLI manifest does not match");
	return cli;
}

function resolveDarwinNpmCli(npm: string | null | undefined): string | null {
	// Same POSIX layout as Linux, but diagnostic-only: a resolution miss falls
	// back to the bare npm PATH and must never change the suite outcome.
	if (!npm) return null;
	try {
		return resolveLinuxNpmCli(npm);
	} catch {
		return null;
	}
}

function fixtureNpmVersion(npmCli: string | null | undefined): string {
	if (!npmCli) return "unavailable";
	try {
		const manifest = JSON.parse(
			readFileSync(join(dirname(dirname(npmCli)), "package.json"), "utf8"),
		) as { name?: unknown; version?: unknown };
		return manifest.name === "npm" && typeof manifest.version === "string"
			? manifest.version
			: "unknown";
	} catch {
		return "unknown";
	}
}

const fixtureDiagnosticsEnabled = (): boolean =>
	process.env.WEBTRANSPORT_FIXTURE_LIFECYCLE === "1";

function fixtureLifecycleObserver(
	phase: string,
	events: string[],
): ((event: string, elapsed: number) => void) | undefined {
	if (!fixtureDiagnosticsEnabled()) return undefined;
	return (event, elapsed) => {
		events.push(phase + " " + event + "=" + Math.round(elapsed) + "ms");
	};
}

function fixturePackageVersion(root: string): string {
	try {
		const manifest = JSON.parse(
			readFileSync(
				join(root, "node_modules/webtransport-package-fixture/package.json"),
				"utf8",
			),
		) as { version?: unknown };
		return typeof manifest.version === "string" ? manifest.version : "unknown";
	} catch {
		return "unavailable";
	}
}

function reportFixtureLifecycle(
	events: string[],
	resolved: {
		node?: string | null;
		npmCli?: string | null;
		packageVersion?: string | null;
		npmVersion?: string | null;
	},
	reportSink?: (detail: string, recorded: string) => void,
): void {
	if (!fixtureDiagnosticsEnabled()) return;
	const detail =
		"fixture lifecycle node=" +
		(resolved.node ?? "default") +
		" npm-cli=" +
		(resolved.npmCli ?? "default") +
		" package=" +
		(resolved.packageVersion ?? "unavailable") +
		" npm-version=" +
		(resolved.npmVersion ?? fixtureNpmVersion(resolved.npmCli));
	(
		reportSink ??
		((line: string, recorded: string) => {
			console.error(line, recorded);
		})
	)(detail, events.join(", "));
}

async function withFixtureLifecycle<T>(
	resolved: {
		node?: string | null;
		npmCli?: string | null;
		npmVersion?: string | null;
	},
	run: (lifecycle: {
		observe: (
			phase: string,
		) => ((event: string, elapsed: number) => void) | undefined;
		setPackageVersion: (version: string) => void;
	}) => Promise<T>,
	reportSink?: (detail: string, recorded: string) => void,
): Promise<T> {
	const events: string[] = [];
	let packageVersion: string | undefined;
	try {
		return await run({
			observe: (phase) => fixtureLifecycleObserver(phase, events),
			setPackageVersion: (version) => {
				packageVersion = version;
			},
		});
	} finally {
		try {
			reportFixtureLifecycle(
				events,
				{ ...resolved, packageVersion },
				reportSink,
			);
		} catch {
			// the report is diagnostic-only; it must never mask the original outcome
		}
	}
}

test("Linux fixture resolves npm CLI and rejects substitutions", () => {
	const root = mkdtempSync(join(tmpdir(), "wt-fixture-linux-npm-"));
	tempRoots.push(root);
	const npmDir = join(root, "npm");
	mkdirSync(join(npmDir, "bin"), { recursive: true });
	const cli = join(npmDir, "bin", "npm-cli.js");
	const manifest = join(npmDir, "package.json");
	writeFileSync(cli, "");
	writeFileSync(
		manifest,
		JSON.stringify({ name: "npm", bin: { npm: "bin/npm-cli.js" } }),
	);
	expect(resolveLinuxNpmCli(cli)).toBe(realpathSync(cli));
	expect(() => resolveLinuxNpmCli(undefined)).toThrow("not found");
	const other = join(npmDir, "bin", "other.js");
	writeFileSync(other, "");
	expect(() => resolveLinuxNpmCli(other)).toThrow("layout");
	writeFileSync(
		manifest,
		JSON.stringify({ name: "other", bin: { npm: "bin/npm-cli.js" } }),
	);
	expect(() => resolveLinuxNpmCli(cli)).toThrow("manifest");
	writeFileSync(
		manifest,
		JSON.stringify({ name: "npm", bin: { npm: "../other.js" } }),
	);
	expect(() => resolveLinuxNpmCli(cli)).toThrow("manifest");
});

test("Windows fixture resolves the adjacent npm CLI and rejects substitutions", () => {
	const root = mkdtempSync(join(tmpdir(), "wt-fixture-npm-layout-"));
	tempRoots.push(root);
	const npmDir = join(root, "node_modules", "npm");
	mkdirSync(join(npmDir, "bin"), { recursive: true });
	const node = join(root, "node.exe");
	const manifest = join(npmDir, "package.json");
	const cli = join(npmDir, "bin", "npm-cli.js");
	writeFileSync(
		manifest,
		JSON.stringify({ name: "npm", bin: { npm: "bin/npm-cli.js" } }),
	);
	writeFileSync(cli, "");
	expect(resolveWindowsNpmCli(node)).toBe(cli);
	expect(() => resolveWindowsNpmCli(join(root, "node.cmd"))).toThrow(
		"node.exe",
	);
	writeFileSync(
		manifest,
		JSON.stringify({ name: "other", bin: { npm: "bin/npm-cli.js" } }),
	);
	expect(() => resolveWindowsNpmCli(node)).toThrow("manifest");
	writeFileSync(
		manifest,
		JSON.stringify({ name: "npm", bin: { npm: "../other.js" } }),
	);
	expect(() => resolveWindowsNpmCli(node)).toThrow("manifest");
});

async function removeFixtureRoot(root: string, remove: typeof rm = rm) {
	await remove(root, {
		recursive: true,
		force: true,
		maxRetries: 5,
		retryDelay: 100,
	});
}

test("fixture cleanup bounds lock retries and propagates unresolved errors", async () => {
	const failure = Object.assign(new Error("locked"), { code: "EBUSY" });
	let options: unknown;
	const remove: typeof rm = async (_path, supplied) => {
		options = supplied;
		throw failure;
	};
	const result = await capturedError(removeFixtureRoot("fixture", remove));
	expect(options).toEqual({
		recursive: true,
		force: true,
		maxRetries: 5,
		retryDelay: 100,
	});
	expect(result).toBe(failure);
});

afterEach(async () => {
	for (const pid of trackedPids.splice(0)) {
		try {
			process.kill(pid, "SIGKILL");
		} catch {
			// The production timeout cleanup should normally have removed it.
		}
	}
	for (const pidFile of trackedPidFiles.splice(0)) {
		if (!existsSync(pidFile)) continue;
		const pid = parsePid(readFileSync(pidFile, "utf8"));
		if (pid === undefined) continue;
		try {
			process.kill(pid, "SIGKILL");
		} catch {
			// The production timeout cleanup should normally have removed it.
		}
	}
	for (const root of tempRoots.splice(0)) {
		await timedFixturePhase("cleanup", () => removeFixtureRoot(root));
	}
});

function createFixtureTarball(root: string, entry = "./index.js"): string {
	const encode = (text: string) => new TextEncoder().encode(text);
	const tarball = join(root, "fixture.tgz");
	writeFileSync(
		tarball,
		createTarGz([
			{
				name: "package/package.json",
				data: encode(
					JSON.stringify({
						name: "webtransport-package-fixture",
						version: "1.0.0",
						type: "module",
						exports: entry,
					}),
				),
			},
			{
				name: "package/index.js",
				data: encode("export const fixture = true;\n"),
			},
		]),
	);
	return tarball;
}

function createHangingRuntime(root: string, descendantPidFile: string): string {
	const runtime = join(root, "fake-deno.js");
	const descendant = join(root, "fake-deno-descendant.js");
	writeFileSync(
		descendant,
		[
			'const { writeFileSync } = require("node:fs");',
			"writeFileSync(process.env.WT_FIXTURE_DESCENDANT_PID_FILE, String(process.pid));",
			'console.log("fixture smoke started");',
			'console.error("fixture smoke stderr");',
			"setInterval(() => {}, 1_000);",
		].join("\n"),
		"utf8",
	);
	writeFileSync(
		runtime,
		[
			"#!/usr/bin/env node",
			'const { spawn } = require("node:child_process");',
			'if (process.argv[2] === "--version") {',
			'  console.log("deno 2.9.3");',
			"  process.exit(0);",
			"}",
			`const child = spawn(process.execPath, [${JSON.stringify(descendant)}], {`,
			'  stdio: "inherit",',
			"});",
			"if (child.pid === undefined) process.exit(1);",
			"setInterval(() => {}, 1_000);",
		].join("\n"),
		"utf8",
	);
	chmodSync(runtime, 0o755);
	trackedPidFiles.push(descendantPidFile);
	return runtime;
}

function parsePid(raw: string): number | undefined {
	const pid = Number(raw);
	return /^[1-9][0-9]*$/.test(raw) &&
		Number.isSafeInteger(pid) &&
		pid <= 2147483647
		? pid
		: undefined;
}
function readPid(file: string): number {
	const pid = parsePid(readFileSync(file, "utf8"));
	if (pid === undefined) throw new Error("Missing or malformed fixture PID");
	return pid;
}
function processIsAlive(
	pid: number,
	probe = (target: number) => process.kill(target, 0),
): boolean {
	try {
		probe(pid);
		return true;
	} catch (error) {
		if ((error as NodeJS.ErrnoException)?.code === "ESRCH") return false;
		throw error;
	}
}

test("PID witnesses require complete numbers and confirmed process absence", () => {
	expect(parsePid("123")).toBe(123);
	for (const invalid of [
		"",
		"0",
		"-1",
		"12x",
		"1e3",
		"1.5",
		"2147483648",
		" 1",
	])
		expect(parsePid(invalid), invalid).toBeUndefined();
	const fail = (code: string) => () => {
		throw Object.assign(new Error(code), { code });
	};
	expect(processIsAlive(123, fail("ESRCH"))).toBe(false);
	expect(
		() => processIsAlive(123, fail("EPERM")),
		"permission denial cannot prove death",
	).toThrow("EPERM");
});

async function expectProcessExit(pidFile: string): Promise<void> {
	expect(existsSync(pidFile)).toBe(true);
	const pid = readPid(pidFile);
	await expectPidExit(pid);
}

async function expectPidExit(pid: number): Promise<void> {
	expect(Number.isSafeInteger(pid) && pid > 0).toBe(true);
	const deadline = Date.now() + 1_000;
	while (processIsAlive(pid) && Date.now() < deadline) {
		await Bun.sleep(25);
	}
	expect(processIsAlive(pid)).toBe(false);
}

async function waitForFile(file: string): Promise<void> {
	const deadline = Date.now() + 3_000;
	while (Date.now() < deadline) {
		if (existsSync(file) && parsePid(readFileSync(file, "utf8")) !== undefined)
			break;
		await Bun.sleep(25);
	}
	expect(existsSync(file)).toBe(true);
	expect(readPid(file), "fixture wrote a valid PID").toBeGreaterThan(0);
}

function spawnHangingProcessTree(descendantPidFile: string) {
	const parentSource = hangingProcessTreeSource(descendantPidFile);
	const child = spawn(process.execPath, ["-e", parentSource], {
		stdio: "ignore",
	});
	if (child.pid !== undefined) trackedPids.push(child.pid);
	trackedPidFiles.push(descendantPidFile);
	return child;
}

function hangingProcessTreeSource(
	descendantPidFile: string,
	commandPidFile?: string,
): string {
	const descendantSource = "setInterval(() => {}, 1_000);";
	return [
		'const { spawn } = require("node:child_process");',
		'const { writeFileSync } = require("node:fs");',
		`const child = spawn(process.execPath, ["-e", ${JSON.stringify(descendantSource)}], { stdio: "ignore" });`,
		`writeFileSync(${JSON.stringify(descendantPidFile)}, String(child.pid));`,
		...(commandPidFile
			? [
					`writeFileSync(${JSON.stringify(commandPidFile)}, String(process.pid));`,
					'console.log("fixture command stdout");',
					'console.error("fixture command stderr");',
				]
			: []),
		"setInterval(() => {}, 1_000);",
	].join("\n");
}

function stubbornProcessTreeSource(descendantPidFile: string): string {
	const descendantSource = [
		'process.on("SIGTERM", () => {});',
		"setInterval(() => {}, 1_000);",
	].join("\n");
	return [
		'const { spawn } = require("node:child_process");',
		'const { writeFileSync } = require("node:fs");',
		`const child = spawn(process.execPath, ["-e", ${JSON.stringify(descendantSource)}], { stdio: "ignore" });`,
		`writeFileSync(${JSON.stringify(descendantPidFile)}, String(child.pid));`,
		'process.on("SIGTERM", () => {});',
		"setInterval(() => {}, 1_000);",
	].join("\n");
}

function createNoopTaskkill(root: string): string {
	const taskkill = join(root, "noop-taskkill");
	writeFileSync(taskkill, ["#!/bin/sh", "exit 0"].join("\n"), "utf8");
	chmodSync(taskkill, 0o755);
	return taskkill;
}

async function runGuarded(
	args: string[],
	env: NodeJS.ProcessEnv,
): Promise<{
	error?: Error;
	status: number | null;
	stdout: string;
	stderr: string;
}> {
	return await new Promise((resolve) => {
		const child = spawn(process.execPath, args, {
			cwd: PROJECT_ROOT,
			detached: process.platform !== "win32",
			env,
			stdio: ["ignore", "pipe", "pipe"],
		});
		let stdout = "";
		let stderr = "";
		let guardExpired = false;
		child.stdout.setEncoding("utf8");
		child.stdout.on("data", (chunk: string) => {
			stdout += chunk;
		});
		child.stderr.setEncoding("utf8");
		child.stderr.on("data", (chunk: string) => {
			stderr += chunk;
		});
		const guard = setTimeout(() => {
			guardExpired = true;
			if (child.pid !== undefined && process.platform !== "win32") {
				try {
					process.kill(-child.pid, "SIGKILL");
					return;
				} catch {
					// Fall through to the direct child handle.
				}
			}
			child.kill("SIGKILL");
		}, 5_000);
		child.once("close", (status) => {
			clearTimeout(guard);
			resolve({
				error: guardExpired
					? new Error("test process exceeded its 5000ms guard")
					: undefined,
				status,
				stdout,
				stderr,
			});
		});
		child.once("error", (error) => {
			clearTimeout(guard);
			resolve({ error, status: null, stdout, stderr });
		});
	});
}

function createHangingTaskkill(root: string): {
	argsFile: string;
	pidFile: string;
} {
	const taskkill = join(root, "taskkill");
	const argsFile = join(root, "taskkill-args.txt");
	const pidFile = join(root, "taskkill.pid");
	writeFileSync(
		taskkill,
		[
			"#!/bin/sh",
			'printf "%s\\n" "$@" > "$WT_FIXTURE_TASKKILL_ARGS_FILE"',
			'printf "%s" "$$" > "$WT_FIXTURE_TASKKILL_PID_FILE"',
			'target="$2"',
			'for child in $(pgrep -P "$target"); do kill -9 "$child" 2>/dev/null || true; done',
			'kill -9 "$target" 2>/dev/null || true',
			"exec sleep 1000",
		].join("\n"),
		"utf8",
	);
	chmodSync(taskkill, 0o755);
	trackedPidFiles.push(pidFile);
	return { argsFile, pidFile };
}

function createFailingTaskkill(root: string): string {
	const taskkill = join(root, "failing-taskkill");
	writeFileSync(
		taskkill,
		[
			"#!/bin/sh",
			'echo "fixture taskkill stdout"',
			'echo "fixture taskkill stderr" >&2',
			"exit 23",
		].join("\n"),
		"utf8",
	);
	chmodSync(taskkill, 0o755);
	return taskkill;
}

function createHangingNpm(root: string): string {
	const npm = join(root, "npm");
	trackedPidFiles.push(join(root, "npm.pid"));
	writeFileSync(
		npm,
		[
			"#!/bin/sh",
			'echo "fixture package helper stdout"',
			'printf "%s" "$$" > "$WT_FIXTURE_NPM_PID_FILE"',
			'echo "fixture package helper stderr" >&2',
			`exec "${process.execPath}" -e 'setInterval(() => {}, 1_000);'`,
		].join("\n"),
		"utf8",
	);
	chmodSync(npm, 0o755);
	return npm;
}

async function capturedError(
	promise: Promise<unknown>,
): Promise<Error | undefined> {
	try {
		await promise;
		return undefined;
	} catch (error) {
		return error instanceof Error ? error : new Error(String(error));
	}
}

function packageCommandRunner(): PackageCommandRunner | undefined {
	const candidate = (packageArtifact as Record<string, unknown>)
		.runPackageCommand;
	expect(typeof candidate).toBe("function");
	return typeof candidate === "function"
		? (candidate as PackageCommandRunner)
		: undefined;
}

test("fixture archive contains the exact package files and exports", () => {
	const root = mkdtempSync(join(tmpdir(), "wt-fixture-archive-"));
	tempRoots.push(root);
	const archive = createFixtureTarball(root);
	const members = readTarGz(readFileSync(archive));
	expect(members.map((member) => member.name)).toEqual([
		"package/index.js",
		"package/package.json",
	]);
	const decode = (data: Uint8Array) => new TextDecoder().decode(data);
	expect(decode(members[0]!.data)).toBe("export const fixture = true;\n");
	expect(JSON.parse(decode(members[1]!.data))).toEqual({
		name: "webtransport-package-fixture",
		version: "1.0.0",
		type: "module",
		exports: "./index.js",
	});
	const first = readFileSync(archive);
	expect(readFileSync(createFixtureTarball(root))).toEqual(first);
});

for (const [entry, valid] of [
	["./index.js", true],
	["./missing.js", false],
] as const) {
	test(`fixture archive ${valid ? "imports its export" : "rejects a missing export"}`, async () => {
		const root = mkdtempSync(join(tmpdir(), "wt-fixture-consumer-"));
		tempRoots.push(root);
		const tarball = createFixtureTarball(root, entry);
		writeFileSync(
			join(root, "package.json"),
			'{"private":true,"type":"module"}',
		);
		const limits = { cwd: root, killGraceMs: 250, treeKillTimeoutMs: 1_500 };
		const node =
			process.platform === "win32"
				? Bun.which("node.exe")
				: process.platform === "linux"
					? Bun.which("node")
					: undefined;
		if (
			process.platform === "linux" &&
			(!node || !existsSync(realpathSync(node)))
		)
			throw new Error("Linux node executable not found");
		const npmCli =
			process.platform === "win32"
				? resolveWindowsNpmCli(node)
				: process.platform === "linux"
					? resolveLinuxNpmCli(Bun.which("npm"))
					: undefined;
		const identityNode =
			process.platform === "win32" ? Bun.which("node.exe") : Bun.which("node");
		const identityNpmCli =
			process.platform === "darwin"
				? resolveDarwinNpmCli(Bun.which("npm"))
				: npmCli;
		let result: Error | undefined;
		await withFixtureLifecycle(
			{
				node: identityNode,
				npmCli: identityNpmCli,
				npmVersion: fixtureNpmVersion(identityNpmCli),
			},
			async (lifecycle) => {
				await timedFixturePhase("install", () =>
					packageArtifact.runPackageCommand(
						node ?? "npm",
						[
							...(npmCli ? [npmCli] : []),
							"install",
							"--offline",
							"--ignore-scripts",
							"--no-audit",
							"--no-fund",
							...(npmCli
								? ["--no-package-lock", "--no-update-notifier", "--no-progress"]
								: []),
							tarball,
						],
						{
							...limits,
							timeoutMs: 5_000,
							label: "fixture install",
							onLifecycle: lifecycle.observe("install"),
						},
					),
				);
				lifecycle.setPackageVersion(fixturePackageVersion(root));
				const consumer = join(root, "consumer.mjs");
				writeFileSync(
					consumer,
					'import { fixture } from "webtransport-package-fixture"; if (fixture !== true) throw Error("invalid value")',
				);
				result = await capturedError(
					timedFixturePhase(
						"import",
						() =>
							packageArtifact.runPackageCommand(node ?? "node", [consumer], {
								...limits,
								timeoutMs: 2_000,
								label: "fixture import",
								onLifecycle: lifecycle.observe("import"),
							}),
						!valid,
					),
				);
			},
		);
		if (valid)
			expect(result, "valid export must import successfully").toBeUndefined();
		else {
			expect(
				result?.message ?? "",
				"missing export must fail import",
			).toContain("fixture import exited with code 1");
			expect(result?.message).toContain("ERR_MODULE_NOT_FOUND");
			expect(result?.message.replaceAll("\\", "/")).toContain(
				"/node_modules/webtransport-package-fixture/missing.js",
			);
		}
	});
}

test("fixture lifecycle reports exactly once through the helper and never masks outcomes", async () => {
	const previous = process.env.WEBTRANSPORT_FIXTURE_LIFECYCLE;
	process.env.WEBTRANSPORT_FIXTURE_LIFECYCLE = "1";
	const reports: string[] = [];
	try {
		const original = new Error("fixture install exited with code 1");
		const failure = await capturedError(
			withFixtureLifecycle(
				{ node: "/injected/node", npmCli: "/injected/npm-cli.js" },
				async (lifecycle) => {
					lifecycle.observe("install")?.("spawn", 2);
					lifecycle.observe("install")?.("exit", 5);
					throw original;
				},
				(detail: string, recorded: string) => {
					reports.push(detail + " | " + recorded);
					throw new Error("report sink must not mask the original outcome");
				},
			),
		);
		expect(
			failure,
			"the exact original error must survive a throwing report sink",
		).toBe(original);
		expect(
			reports.length,
			"the helper must report exactly once on failure",
		).toBe(1);
		expect(reports[0], "the report must carry phase-labeled events").toContain(
			"install spawn=2ms, install exit=5ms",
		);
		expect(
			reports[0],
			"the report must record resolved binaries and an unavailable package version",
		).toContain(
			"node=/injected/node npm-cli=/injected/npm-cli.js package=unavailable",
		);
		expect(
			reports[0],
			"the failure report must carry the manifest npm version",
		).toContain("npm-version=unknown");
		const success = await withFixtureLifecycle(
			{ node: "/injected/node", npmCli: null },
			async (lifecycle) => {
				lifecycle.setPackageVersion("1.0.0");
				lifecycle.observe("import")?.("close", 3);
				return "primary-result" as const;
			},
			(detail: string, recorded: string) => {
				reports.push(detail + " | " + recorded);
			},
		);
		expect(success, "the helper must return the original result").toBe(
			"primary-result",
		);
		expect(
			reports.length,
			"the helper must report exactly once on success too",
		).toBe(2);
		expect(
			reports[1],
			"the success report must record the package version and defaults",
		).toContain("npm-cli=default package=1.0.0");
		expect(
			reports[1],
			"the success report must carry the manifest npm version",
		).toContain("npm-version=unavailable");
		expect(
			reports[1],
			"the success report must label the import phase",
		).toContain("import close=3ms");
	} finally {
		if (previous === undefined)
			delete process.env.WEBTRANSPORT_FIXTURE_LIFECYCLE;
		else process.env.WEBTRANSPORT_FIXTURE_LIFECYCLE = previous;
	}
});

test.serial.skipIf(process.platform === "win32")(
	"exact-package smoke kills its hanging runtime descendant and preserves diagnostics",
	async () => {
		const root = mkdtempSync(join(tmpdir(), "wt-package-smoke-test-"));
		tempRoots.push(root);
		const tarball = createFixtureTarball(root);
		const descendantPidFile = join(root, "descendant.pid");
		const runtime = createHangingRuntime(root, descendantPidFile);
		const startedAt = Date.now();
		const result = await runGuarded(
			[
				"scripts/test-package-artifact.ts",
				"smoke",
				tarball,
				"--runtime",
				"deno",
			],
			{
				...process.env,
				WEBTRANSPORT_DENO_COMMAND: runtime,
				WEBTRANSPORT_PACKAGE_SMOKE_TIMEOUT_MS: "1500",
				WT_FIXTURE_DESCENDANT_PID_FILE: descendantPidFile,
			},
		);
		const elapsedMs = Date.now() - startedAt;

		expect(result.error).toBeUndefined();
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("deno smoke timed out after 1500ms");
		expect(result.stderr).toContain("fixture smoke started");
		expect(result.stderr).toContain("fixture smoke stderr");
		expect(elapsedMs, "smoke deadline not early").toBeGreaterThanOrEqual(1490);
		expect(elapsedMs).toBeLessThan(5_000);
		await expectProcessExit(descendantPidFile);
	},
);

test.serial.skipIf(process.platform !== "win32")(
	"win32 taskkill removes a genuine runtime descendant",
	async () => {
		const root = mkdtempSync(join(tmpdir(), "wt-package-smoke-win32-test-"));
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		const child = spawnHangingProcessTree(descendantPidFile);
		await waitForFile(descendantPidFile);
		const startedAt = Date.now();
		await runBoundedWindowsTreeKill(child.pid as number, 5_000);

		expect(Date.now() - startedAt).toBeLessThan(7_000);
		await expectPidExit(child.pid as number);
		await expectProcessExit(descendantPidFile);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"mocked win32 tree cleanup bounds taskkill and removes a genuine descendant",
	async () => {
		const root = mkdtempSync(join(tmpdir(), "wt-package-smoke-win32-test-"));
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		const child = spawnHangingProcessTree(descendantPidFile);
		const taskkill = createHangingTaskkill(root);
		await waitForFile(descendantPidFile);
		const previousArgsFile = process.env.WT_FIXTURE_TASKKILL_ARGS_FILE;
		const previousPidFile = process.env.WT_FIXTURE_TASKKILL_PID_FILE;
		process.env.WT_FIXTURE_TASKKILL_ARGS_FILE = taskkill.argsFile;
		process.env.WT_FIXTURE_TASKKILL_PID_FILE = taskkill.pidFile;
		const startedAt = Date.now();
		let cleanupError: Error | undefined;
		try {
			cleanupError = await capturedError(
				runBoundedWindowsTreeKill(
					child.pid as number,
					1_500,
					join(root, "taskkill"),
				),
			);
		} finally {
			if (previousArgsFile === undefined)
				delete process.env.WT_FIXTURE_TASKKILL_ARGS_FILE;
			else process.env.WT_FIXTURE_TASKKILL_ARGS_FILE = previousArgsFile;
			if (previousPidFile === undefined)
				delete process.env.WT_FIXTURE_TASKKILL_PID_FILE;
			else process.env.WT_FIXTURE_TASKKILL_PID_FILE = previousPidFile;
		}
		const elapsedMs = Date.now() - startedAt;

		expect(readFileSync(taskkill.argsFile, "utf8").trim().split("\n")).toEqual([
			"/PID",
			String(child.pid),
			"/T",
			"/F",
		]);
		expect(cleanupError?.message).toContain("taskkill timed out after 1500ms");
		expect(elapsedMs, "taskkill deadline not early").toBeGreaterThanOrEqual(
			1490,
		);
		expect(elapsedMs).toBeLessThan(3_000);
		await expectPidExit(child.pid as number);
		await expectProcessExit(descendantPidFile);
		await expectProcessExit(taskkill.pidFile);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"win32 tree cleanup rejects when taskkill cannot start",
	async () => {
		const root = mkdtempSync(
			join(tmpdir(), "wt-package-smoke-missing-taskkill-"),
		);
		tempRoots.push(root);
		const startedAt = Date.now();
		const cleanupError = await capturedError(
			runBoundedWindowsTreeKill(123_456, 5_000, join(root, "missing-taskkill")),
		);

		expect(cleanupError?.message).toContain("taskkill failed to start");
		expect(Date.now() - startedAt).toBeLessThan(3_000);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"win32 tree cleanup rejects nonzero taskkill without claiming a live descendant was removed",
	async () => {
		const root = mkdtempSync(
			join(tmpdir(), "wt-package-smoke-failing-taskkill-"),
		);
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		const child = spawnHangingProcessTree(descendantPidFile);
		await waitForFile(descendantPidFile);
		const cleanupError = await capturedError(
			runBoundedWindowsTreeKill(
				child.pid as number,
				1_500,
				createFailingTaskkill(root),
			),
		);
		const descendantPid = readPid(descendantPidFile);

		expect(cleanupError?.message).toContain("taskkill exited with code 23");
		expect(cleanupError?.message).toContain("fixture taskkill stdout");
		expect(cleanupError?.message).toContain("fixture taskkill stderr");
		expect(processIsAlive(child.pid as number)).toBe(true);
		expect(processIsAlive(descendantPid)).toBe(true);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"bounded command reports unproven win32 cleanup and uses its direct-child fallback",
	async () => {
		const runPackageCommand = packageCommandRunner();
		if (!runPackageCommand) return;
		const root = mkdtempSync(
			join(tmpdir(), "wt-package-command-cleanup-failure-"),
		);
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		const commandPidFile = join(root, "command.pid");
		trackedPidFiles.push(descendantPidFile, commandPidFile);
		const cleanupError = await capturedError(
			runPackageCommand(
				process.execPath,
				["-e", hangingProcessTreeSource(descendantPidFile, commandPidFile)],
				{
					cwd: root,
					label: "fixture windows command",
					platform: "win32",
					timeoutMs: 1_500,
					windowsTreeKillCommand: createFailingTaskkill(root),
				},
			),
		);
		await waitForFile(descendantPidFile);
		const descendantPid = readPid(descendantPidFile);

		expect(cleanupError?.message).toContain(
			"process-tree cleanup failed: taskkill exited with code 23",
		);
		expect(cleanupError?.message).toContain("fixture command stdout");
		expect(cleanupError?.message).toContain("fixture command stderr");
		await expectProcessExit(commandPidFile);
		expect(processIsAlive(descendantPid)).toBe(true);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"posix cleanup stops waiting once the process tree has exited",
	async () => {
		const runPackageCommand = packageCommandRunner();
		if (!runPackageCommand) return;
		const root = mkdtempSync(join(tmpdir(), "wt-package-cleanup-prompt-"));
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		trackedPidFiles.push(descendantPidFile);
		const startedAt = Date.now();
		const cleanupError = await capturedError(
			runPackageCommand(
				process.execPath,
				["-e", hangingProcessTreeSource(descendantPidFile)],
				{
					cwd: root,
					killGraceMs: 3_000,
					label: "fixture prompt-exit command",
					timeoutMs: 500,
					treeKillTimeoutMs: 3_000,
				},
			),
		);
		const elapsedMs = Date.now() - startedAt;

		expect(cleanupError?.message).toContain("timed out after 500ms");
		expect(cleanupError?.message).not.toContain("unproven");
		expect(elapsedMs, "command deadline not early").toBeGreaterThanOrEqual(490);
		expect(elapsedMs).toBeLessThan(2_000);
		expect(
			processIsAlive(readPid(descendantPidFile)),
			"prompt cleanup must reap descendant before returning",
		).toBe(false);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"posix cleanup proves descendant exit before reporting the timeout",
	async () => {
		const runPackageCommand = packageCommandRunner();
		if (!runPackageCommand) return;
		const root = mkdtempSync(join(tmpdir(), "wt-package-cleanup-proof-"));
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		trackedPidFiles.push(descendantPidFile);
		const cleanupError = await capturedError(
			runPackageCommand(
				process.execPath,
				["-e", stubbornProcessTreeSource(descendantPidFile)],
				{
					cwd: root,
					killGraceMs: 200,
					label: "fixture stubborn command",
					timeoutMs: 750,
					treeKillTimeoutMs: 3_000,
				},
			),
		);
		const descendantPid = readPid(descendantPidFile);

		expect(cleanupError?.message).toContain("timed out after 750ms");
		expect(cleanupError?.message).not.toContain("unproven");
		expect(processIsAlive(descendantPid)).toBe(false);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"posix cleanup reports descendant exit unproven when it cannot prove the tree died",
	async () => {
		const runPackageCommand = packageCommandRunner();
		if (!runPackageCommand) return;
		const root = mkdtempSync(join(tmpdir(), "wt-package-cleanup-unproven-"));
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		trackedPidFiles.push(descendantPidFile);
		const cleanupError = await capturedError(
			runPackageCommand(
				process.execPath,
				["-e", stubbornProcessTreeSource(descendantPidFile)],
				{
					cwd: root,
					killGraceMs: 50,
					label: "fixture unprovable command",
					timeoutMs: 750,
					treeKillTimeoutMs: 0,
				},
			),
		);

		expect(cleanupError?.message).toContain("timed out after 750ms");
		expect(cleanupError?.message).toContain("descendant exit unproven");
		await expectProcessExit(descendantPidFile);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"win32 cleanup does not claim success when taskkill leaves the tree alive",
	async () => {
		const runPackageCommand = packageCommandRunner();
		if (!runPackageCommand) return;
		const root = mkdtempSync(join(tmpdir(), "wt-package-cleanup-win32-noop-"));
		tempRoots.push(root);
		const descendantPidFile = join(root, "descendant.pid");
		trackedPidFiles.push(descendantPidFile);
		const cleanupError = await capturedError(
			runPackageCommand(
				process.execPath,
				["-e", stubbornProcessTreeSource(descendantPidFile)],
				{
					cwd: root,
					killGraceMs: 50,
					label: "fixture win32 noop-taskkill command",
					platform: "win32",
					timeoutMs: 750,
					treeKillTimeoutMs: 250,
					windowsTreeKillCommand: createNoopTaskkill(root),
				},
			),
		);
		await waitForFile(descendantPidFile);
		const descendantPid = readPid(descendantPidFile);

		expect(cleanupError?.message).toContain("timed out after 750ms");
		expect(cleanupError?.message).toContain("descendant exit unproven");
		expect(cleanupError?.message).not.toContain("cleanup failed");
		expect(processIsAlive(descendantPid)).toBe(true);
	},
);

test.serial.skipIf(process.platform === "win32")(
	"canonical package check bounds a hanging non-smoke npm command",
	async () => {
		const root = mkdtempSync(join(tmpdir(), "wt-package-command-timeout-"));
		tempRoots.push(root);
		createHangingNpm(root);
		const startedAt = Date.now();
		const result = await runGuarded(
			["scripts/test-package-artifact.ts", "check"],
			{
				...process.env,
				PATH: `${root}:${process.env.PATH ?? ""}`,
				WEBTRANSPORT_PACKAGE_COMMAND_TIMEOUT_MS: "1500",
				WT_FIXTURE_NPM_PID_FILE: join(root, "npm.pid"),
			},
		);

		expect(result.error).toBeUndefined();
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("npm pack timed out after 1500ms");
		expect(result.stderr).toContain("fixture package helper stdout");
		expect(result.stderr).toContain("fixture package helper stderr");
		expect(
			Date.now() - startedAt,
			"pack deadline not early",
		).toBeGreaterThanOrEqual(1490);
		expect(Date.now() - startedAt).toBeLessThan(5_000);
		expect(
			processIsAlive(readPid(join(root, "npm.pid"))),
			"pack timeout must reap npm",
		).toBe(false);
	},
);

function fixturePackFiles(omit: string[] = []): { path: string }[] {
	const paths = [
		"package.json",
		"README.md",
		"LICENSE",
		"dist/index.js",
		"dist/index.d.ts",
		"dist/wasm.js",
		"dist/wasm.d.ts",
		"dist/portable.js",
		"dist/portable.d.ts",
		"dist/sink-reader.js",
		"dist/sink-reader.d.ts",
		"wasm-dist/PRODUCTION_BUILD.json",
		"wasm-dist/SHA256SUMS",
		"wasm-dist/node/package.json",
		"wasm-dist/node/webtransport_wasm.js",
		"wasm-dist/node/webtransport_wasm.d.ts",
		"wasm-dist/node/webtransport_wasm_bg.wasm",
		"wasm-dist/web/webtransport_wasm.js",
		"wasm-dist/web/webtransport_wasm.d.ts",
		"wasm-dist/web/webtransport_wasm_bg.wasm",
		`prebuilds/webtransport-native.${process.platform}-${process.arch}${process.platform === "linux" ? "-gnu" : process.platform === "win32" ? "-msvc" : ""}.node`,
		"prebuilds/SHA256SUMS",
	];
	return paths.filter((p) => !omit.includes(p)).map((p) => ({ path: p }));
}

test("package manifest check passes when every exports target is packed", () => {
	expect(() =>
		packageArtifact.assertPackageManifest({ files: fixturePackFiles() }),
	).not.toThrow();
});

test("package manifest check names the ./portable subpath when its entry is missing", () => {
	expect(() =>
		packageArtifact.assertPackageManifest({
			files: fixturePackFiles(["dist/portable.js"]),
		}),
	).toThrow(/dist\/portable\.js \(exports "\.\/portable"\)/);
});

test("package manifest check names the ./sink-reader subpath when its types are missing", () => {
	expect(() =>
		packageArtifact.assertPackageManifest({
			files: fixturePackFiles(["dist/sink-reader.d.ts"]),
		}),
	).toThrow(/dist\/sink-reader\.d\.ts \(exports "\.\/sink-reader"\)/);
});

test("package manifest check derives targets from the given exports map", () => {
	expect(() =>
		packageArtifact.assertPackageManifest(
			{ files: fixturePackFiles() },
			{ "./extra": { import: "./dist/extra.js", types: "./dist/extra.d.ts" } },
		),
	).toThrow(/dist\/extra\.js \(exports "\.\/extra"\)/);
});

test("R5P2 package manifest rejects a substituted ABI", () => {
	const files = fixturePackFiles();
	const binary = files.find((file) => file.path.endsWith(".node"));
	if (!binary) throw new Error("Missing binary fixture");
	binary.path = `prebuilds/webtransport-native.${process.platform}-${process.arch}-musl.node`;
	expect(
		() => packageArtifact.assertPackageManifest({ files }),
		"package must contain canonical host ABI",
	).toThrow("prebuilds/webtransport-native.");
});

test("R5P5 package deadlines accept canonical timer milliseconds", () => {
	const key = "WT_TEST_PACKAGE_TIMEOUT";
	const previous = process.env[key];
	try {
		delete process.env[key];
		expect(envInteger(key, 1500)).toBe(1500);
		for (const value of ["1", "2147483647"]) {
			process.env[key] = value;
			expect(envInteger(key, 0)).toBe(Number(value));
		}
		for (const value of ["2147483648", "3ms", "1.5", "01", "0", " 1", "1e2"]) {
			process.env[key] = value;
			expect(() => envInteger(key, 1000), "unsafe timer refused").toThrow(
				"positive integer",
			);
		}
	} finally {
		if (previous === undefined) delete process.env[key];
		else process.env[key] = previous;
	}
});

test.serial.skipIf(process.platform === "win32")(
	"R5E14 zero-exit package helpers cannot omit runtime or smoke evidence",
	async () => {
		const root = mkdtempSync(join(tmpdir(), "wt-smoke-evidence-"));
		tempRoots.push(root);
		const input = join(root, "fixture.tgz");
		writeFileSync(input, "fixture");
		const npm = join(root, "npm");
		const runtime = join(root, "fixture-deno");
		writeFileSync(npm, "#!/bin/sh\nexit 0\n", { mode: 0o755 });
		writeFileSync(
			runtime,
			[
				"#!/bin/sh",
				'if [ "$1" = "--version" ]; then echo "deno $TEST_DENO_VERSION"; exit 0; fi',
				'if [ "$TEST_DENO_MARKER" = "yes" ]; then echo "deno exact-package import + datagram + uni + bidi smoke OK"; fi',
				"exit 0",
			].join("\n"),
			{ mode: 0o755 },
		);
		const run = (version: string, marker: string) =>
			runGuarded(
				[
					"scripts/test-package-artifact.ts",
					"smoke",
					input,
					"--runtime",
					"deno",
				],
				{
					...process.env,
					PATH: `${root}:${process.env.PATH ?? ""}`,
					WEBTRANSPORT_PACKAGE_MATRIX_NODE: "22.23.1",
					WEBTRANSPORT_DENO_COMMAND: runtime,
					TEST_DENO_VERSION: version,
					TEST_DENO_MARKER: marker,
				},
			);
		const control = await run("2.9.3", "yes");
		expect(control.status, control.stderr).toBe(0);
		const wrong = await run("2.9.2", "yes");
		expect(wrong.stderr, "package CLI must enforce runtime pin").toContain(
			"unexpected deno version",
		);
		expect(wrong.status).toBe(1);
		const empty = await run("2.9.3", "no");
		expect(
			empty.stderr,
			"package CLI must require observed smoke completion",
		).toContain("missing or ambiguous deno smoke completion");
		expect(empty.status).toBe(1);
	},
);
