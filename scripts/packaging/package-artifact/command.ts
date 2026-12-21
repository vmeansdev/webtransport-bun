import { spawn } from "node:child_process";
import { mkdtempSync, openSync } from "node:fs";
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
		onLifecycle?: (event: string, elapsedMs: number) => void;
		/** Internal test seam for capture failure and deadline controls. */
		captureIO?: {
			read: typeof readCapturedText;
			remove: (path: string) => Promise<void>;
		};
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

	const started = performance.now();
	const mark = (event: string) => {
		try {
			options.onLifecycle?.(event, performance.now() - started);
		} catch {
			/* diagnostic only */
		}
	};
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
			const detail = error instanceof Error ? error.message : String(error);
			const primary = `${label} failed to start: ${detail}`;
			void (async () => {
				let timer: ReturnType<typeof setTimeout> | undefined;
				try {
					await Promise.race([
						Promise.resolve().then(() =>
							rm(captureDir, { recursive: true, force: true }),
						),
						new Promise<never>((_, fail) => {
							timer = setTimeout(
								() => fail(new Error("capture removal timed out")),
								killGraceMs + treeKillTimeoutMs,
							);
						}),
					]);
					reject(new Error(primary));
				} catch (cleanupError) {
					reject(
						new Error(
							primary +
								"; capture removal failed; directory may remain " +
								captureDir +
								": " +
								String(cleanupError),
						),
					);
				} finally {
					if (timer !== undefined) clearTimeout(timer);
				}
			})();
			return;
		}
		mark("spawn-returned");
		closeQuietly(stdoutFd);
		closeQuietly(stderrFd);

		let finished = false;
		let timedOut = false;
		let cleanupDeadline: number | undefined;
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
			// Preserve the command outcome before any capture or removal can fail.
			const primary = timedOut
				? `${label} timed out after ${timeoutMs}ms${describeCleanupOutcome(cleanupOutcome)}`
				: error
					? `${label} failed to start: ${error.message}`
					: signal
						? `${label} terminated by signal ${signal}`
						: (code ?? 0) !== 0
							? `${label} exited with code ${code}`
							: "";
			if (timedOut) child.unref();
			let stdout = "";
			let stderr = "";
			const failures: string[] = [];
			const deadline =
				cleanupDeadline ?? performance.now() + killGraceMs + treeKillTimeoutMs;
			const bounded = async <T>(
				name: string,
				operation: () => Promise<T>,
			): Promise<T> => {
				let timer: ReturnType<typeof setTimeout> | undefined;
				try {
					const remaining = Math.max(0, deadline - performance.now());
					const timeout = new Promise<never>((_, rejectTimeout) => {
						timer = setTimeout(
							() => rejectTimeout(new Error(name + " timed out")),
							remaining,
						);
					});
					// Promise.race observes a late rejection from the operation.
					return await Promise.race([
						Promise.resolve().then(operation),
						timeout,
					]);
				} finally {
					if (timer !== undefined) clearTimeout(timer);
				}
			};
			const detail = (e: unknown) =>
				e instanceof Error ? e.message : String(e);
			const captured = await Promise.allSettled([
				bounded("stdout capture", () =>
					(options.captureIO?.read ?? readCapturedText)(stdoutPath),
				),
				bounded("stderr capture", () =>
					(options.captureIO?.read ?? readCapturedText)(stderrPath),
				),
			]);
			if (captured[0].status === "fulfilled") stdout = captured[0].value;
			else failures.push("stdout capture: " + detail(captured[0].reason));
			if (captured[1].status === "fulfilled") stderr = captured[1].value;
			else failures.push("stderr capture: " + detail(captured[1].reason));
			mark("capture-cleanup-start");
			try {
				await bounded("capture removal", () =>
					options.captureIO
						? options.captureIO.remove(captureDir)
						: rm(captureDir, { recursive: true, force: true }),
				);
				mark("capture-cleanup-complete");
			} catch (e) {
				failures.push(
					"capture removal failed; directory may remain " +
						captureDir +
						": " +
						detail(e),
				);
			}
			if (primary || failures.length) {
				reject(
					new Error(
						[primary, ...failures].filter(Boolean).join("\n") +
							formatCapturedOutput(stdout, stderr),
					),
				);
				return;
			}
			if (options.echoOutput && stdout.length > 0) process.stdout.write(stdout);
			if (options.echoOutput && stderr.length > 0) process.stderr.write(stderr);
			resolve(stdout);
		};

		child.once("spawn", () => mark("spawn"));
		child.once("exit", () => mark("exit"));
		child.once("close", () => mark("close"));
		child.once("error", (error) => {
			if (!timedOut) void finish(error);
		});
		child.once("close", (code, signal) => {
			if (!timedOut) void finish(undefined, code, signal);
		});

		timeoutHandle = setTimeout(() => {
			mark("deadline");
			cleanupDeadline = performance.now() + killGraceMs + treeKillTimeoutMs;
			timedOut = true;
			void terminateCommandProcessTree(
				child,
				killGraceMs,
				treeKillTimeoutMs,
				platform,
				options.windowsTreeKillCommand,
			)
				.then((outcome) => {
					mark("tree-cleanup-complete");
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
