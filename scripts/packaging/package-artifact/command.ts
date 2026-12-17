import { spawn } from "node:child_process";
import { mkdtempSync, openSync, rmSync } from "node:fs";
import { rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import {
	DEFAULT_COMMAND_TIMEOUT_MS,
	DEFAULT_SMOKE_KILL_GRACE_MS,
	DEFAULT_SMOKE_TIMEOUT_MS,
	DEFAULT_SMOKE_TREE_KILL_TIMEOUT_MS,
	root,
} from "./config.ts";
import { envInteger, formatCapturedOutput, sharedEnv } from "./process-env.ts";
import {
	closeQuietly,
	describeCleanupOutcome,
	readCapturedText,
	type TreeCleanupOutcome,
	terminateCommandProcessTree,
} from "./process-tree.ts";

export async function runPackageCommand(
	command: string,
	args: string[],
	options: {
		cwd?: string;
		echoOutput?: boolean;
		killGraceMs?: number;
		label?: string;
		platform?: NodeJS.Platform;
		timeoutMs?: number;
		treeKillTimeoutMs?: number;
		windowsTreeKillCommand?: string;
	},
): Promise<string> {
	const timeoutMs =
		options.timeoutMs ??
		envInteger(
			"WEBTRANSPORT_PACKAGE_COMMAND_TIMEOUT_MS",
			DEFAULT_COMMAND_TIMEOUT_MS,
		);
	const killGraceMs =
		options.killGraceMs ??
		envInteger(
			"WEBTRANSPORT_PACKAGE_SMOKE_KILL_GRACE_MS",
			DEFAULT_SMOKE_KILL_GRACE_MS,
		);
	const treeKillTimeoutMs =
		options.treeKillTimeoutMs ??
		envInteger(
			"WEBTRANSPORT_PACKAGE_SMOKE_TREE_KILL_TIMEOUT_MS",
			DEFAULT_SMOKE_TREE_KILL_TIMEOUT_MS,
		);
	const platform = options.platform ?? process.platform;
	const label = options.label ?? `${command} ${args.join(" ")}`;

	return await new Promise<string>((resolve, reject) => {
		const captureDir = mkdtempSync(
			path.join(tmpdir(), "webtransport-command-capture-"),
		);
		const stdoutPath = path.join(captureDir, "stdout.log");
		const stderrPath = path.join(captureDir, "stderr.log");
		let stdoutFd: number | undefined;
		let stderrFd: number | undefined;
		let child: ReturnType<typeof spawn>;
		try {
			stdoutFd = openSync(stdoutPath, "w");
			stderrFd = openSync(stderrPath, "w");
			child = spawn(command, args, {
				cwd: options.cwd ?? root,
				env: sharedEnv(),
				detached: platform !== "win32",
				stdio: ["ignore", stdoutFd, stderrFd],
			});
		} catch (error) {
			closeQuietly(stdoutFd);
			closeQuietly(stderrFd);
			rmSync(captureDir, { recursive: true, force: true });
			const detail = error instanceof Error ? error.message : String(error);
			reject(new Error(`${label} failed to start: ${detail}`));
			return;
		}
		closeQuietly(stdoutFd);
		closeQuietly(stderrFd);

		let finished = false;
		let timedOut = false;
		let cleanupOutcome: TreeCleanupOutcome = { kind: "completed" };
		let timeoutHandle: ReturnType<typeof setTimeout> | undefined;

		const cleanup = () => {
			if (timeoutHandle !== undefined) clearTimeout(timeoutHandle);
		};

		const finish = async (
			error?: Error,
			code?: number | null,
			signal?: NodeJS.Signals | null,
		): Promise<void> => {
			if (finished) return;
			finished = true;
			cleanup();
			let stdout = "";
			let stderr = "";
			try {
				[stdout, stderr] = await Promise.all([
					readCapturedText(stdoutPath),
					readCapturedText(stderrPath),
				]);
			} catch (captureError) {
				const detail =
					captureError instanceof Error
						? captureError.message
						: String(captureError);
				reject(new Error(`${label} could not read captured output: ${detail}`));
				return;
			} finally {
				await rm(captureDir, { recursive: true, force: true });
			}
			if (timedOut) {
				child.unref();
				const cleanupDetail = describeCleanupOutcome(cleanupOutcome);
				reject(
					new Error(
						`${label} timed out after ${timeoutMs}ms${cleanupDetail}${formatCapturedOutput(stdout, stderr)}`,
					),
				);
				return;
			}
			if (error) {
				reject(
					new Error(
						`${label} failed to start: ${error.message}${formatCapturedOutput(stdout, stderr)}`,
					),
				);
				return;
			}
			if (signal) {
				reject(
					new Error(
						`${label} terminated by signal ${signal}${formatCapturedOutput(stdout, stderr)}`,
					),
				);
				return;
			}
			if ((code ?? 0) !== 0) {
				reject(
					new Error(
						`${label} exited with code ${code}${formatCapturedOutput(stdout, stderr)}`,
					),
				);
				return;
			}
			if (options.echoOutput && stdout.length > 0) process.stdout.write(stdout);
			if (options.echoOutput && stderr.length > 0) process.stderr.write(stderr);
			resolve(stdout);
		};

		child.once("error", (error) => {
			if (!timedOut) void finish(error);
		});
		child.once("close", (code, signal) => {
			if (!timedOut) void finish(undefined, code, signal);
		});

		timeoutHandle = setTimeout(() => {
			timedOut = true;
			void terminateCommandProcessTree(
				child,
				killGraceMs,
				treeKillTimeoutMs,
				platform,
				options.windowsTreeKillCommand,
			)
				.then((outcome) => {
					cleanupOutcome = outcome;
				})
				.catch((error) => {
					cleanupOutcome = {
						kind: "command-failed",
						error: error instanceof Error ? error : new Error(String(error)),
					};
				})
				.finally(() => void finish());
		}, timeoutMs);
	});
}

export async function runSmokeCommand(
	command: string,
	args: string[],
	options: {
		cwd: string;
		label: string;
		echoOnSuccess?: boolean;
		timeoutMs?: number;
	},
): Promise<string> {
	return runPackageCommand(command, args, {
		cwd: options.cwd,
		echoOutput: options.echoOnSuccess !== false,
		label: options.label,
		timeoutMs:
			options.timeoutMs ??
			envInteger(
				"WEBTRANSPORT_PACKAGE_SMOKE_TIMEOUT_MS",
				DEFAULT_SMOKE_TIMEOUT_MS,
			),
	});
}
