import { spawn } from "node:child_process";
import { closeSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { EXIT_POLL_INTERVAL_MS } from "./config.ts";
import { formatCapturedOutput, sharedEnv } from "./process-env.ts";

export function wait(delayMs: number): Promise<void> {
	return new Promise((resolve) => setTimeout(resolve, delayMs));
}

export function closeQuietly(fd: number | undefined): void {
	if (fd === undefined) return;
	try {
		closeSync(fd);
	} catch {
		// Best-effort cleanup for parent-side capture handles.
	}
}

export async function readCapturedText(file: string): Promise<string> {
	try {
		return await readFile(file, "utf8");
	} catch (error) {
		const code =
			typeof error === "object" && error !== null && "code" in error
				? String((error as { code?: unknown }).code)
				: "";
		if (code === "ENOENT") return "";
		throw error;
	}
}

export type TreeCleanupOutcome =
	| { kind: "completed" }
	| { kind: "unproven"; detail: string }
	| { kind: "command-failed"; error: Error }
	| { kind: "command-timed-out"; error: Error };

export function liveness(target: number): boolean {
	try {
		process.kill(target, 0);
		return true;
	} catch (error) {
		const code =
			typeof error === "object" && error !== null && "code" in error
				? String((error as { code?: unknown }).code)
				: "";
		// EPERM means the target still exists but belongs to another user.
		return code === "EPERM";
	}
}

export async function waitForExit(
	target: number,
	budgetMs: number,
): Promise<boolean> {
	const deadline = Date.now() + Math.max(budgetMs, 0);
	for (;;) {
		if (!liveness(target)) return true;
		const remainingMs = deadline - Date.now();
		if (remainingMs <= 0) return false;
		await wait(Math.min(EXIT_POLL_INTERVAL_MS, remainingMs));
	}
}

export function signalPosixProcessTree(
	pid: number,
	child: ReturnType<typeof spawn>,
	signal: NodeJS.Signals,
): void {
	try {
		process.kill(-pid, signal);
		return;
	} catch {
		// Fall back to the direct child when process-group signaling is unavailable.
	}
	try {
		child.kill(signal);
	} catch {
		// Best-effort cleanup after a smoke timeout.
	}
}

export async function runBoundedWindowsTreeKill(
	pid: number,
	timeoutMs: number,
	command = "taskkill",
): Promise<void> {
	await new Promise<void>((resolve, reject) => {
		let killer: ReturnType<typeof spawn>;
		try {
			killer = spawn(command, ["/PID", String(pid), "/T", "/F"], {
				env: sharedEnv(),
				stdio: ["ignore", "pipe", "pipe"],
				windowsHide: true,
			});
		} catch (error) {
			const detail = error instanceof Error ? error.message : String(error);
			reject(new Error(`taskkill failed to start: ${detail}`));
			return;
		}

		let stdout = "";
		let stderr = "";
		let settled = false;
		let timeoutHandle: ReturnType<typeof setTimeout> | undefined;
		const finish = (error?: Error) => {
			if (settled) return;
			settled = true;
			if (timeoutHandle !== undefined) clearTimeout(timeoutHandle);
			if (error) reject(error);
			else resolve();
		};
		const fail = (message: string) =>
			finish(new Error(`${message}${formatCapturedOutput(stdout, stderr)}`));

		killer.stdout?.setEncoding("utf8");
		killer.stdout?.on("data", (chunk: string) => {
			stdout += chunk;
		});
		killer.stderr?.setEncoding("utf8");
		killer.stderr?.on("data", (chunk: string) => {
			stderr += chunk;
		});
		killer.once("error", (error) =>
			fail(`taskkill failed to start: ${error.message}`),
		);
		killer.once("close", (code, signal) => {
			if (signal) {
				fail(`taskkill terminated by signal ${signal}`);
				return;
			}
			if ((code ?? 0) !== 0) {
				fail(`taskkill exited with code ${code}`);
				return;
			}
			finish();
		});
		timeoutHandle = setTimeout(() => {
			try {
				killer.kill("SIGKILL");
			} catch {
				// The killer may already have exited between the timer and this call.
			}
			killer.stdout?.destroy();
			killer.stderr?.destroy();
			killer.unref();
			fail(`taskkill timed out after ${timeoutMs}ms`);
		}, timeoutMs);
	});
}

export async function terminateCommandProcessTree(
	child: ReturnType<typeof spawn>,
	killGraceMs: number,
	treeKillTimeoutMs: number,
	platform: NodeJS.Platform,
	windowsTreeKillCommand?: string,
): Promise<TreeCleanupOutcome> {
	if (child.pid === undefined) return { kind: "completed" };
	if (platform === "win32") {
		let cleanupError: Error | undefined;
		try {
			await runBoundedWindowsTreeKill(
				child.pid,
				treeKillTimeoutMs,
				windowsTreeKillCommand,
			);
		} catch (error) {
			cleanupError = error instanceof Error ? error : new Error(String(error));
		}
		// taskkill owns whole-tree cleanup; killing the direct child is a fallback
		// that reclaims the root only, so it never counts as tree-wide proof.
		const killDirectChildFallback = () => {
			try {
				child.kill("SIGKILL");
			} catch {
				// The child may already have exited.
			}
		};
		if (cleanupError) {
			killDirectChildFallback();
			return cleanupError.message.startsWith("taskkill timed out")
				? { kind: "command-timed-out", error: cleanupError }
				: { kind: "command-failed", error: cleanupError };
		}
		if (await waitForExit(child.pid, killGraceMs)) return { kind: "completed" };
		killDirectChildFallback();
		return {
			kind: "unproven",
			detail: `taskkill reported success but pid ${child.pid} was still alive after ${killGraceMs}ms`,
		};
	}

	signalPosixProcessTree(child.pid, child, "SIGTERM");
	// A detached child leads its own group, so -pid covers every descendant
	// that has not escaped into a new session.
	const group = -child.pid;
	if (await waitForExit(group, killGraceMs)) return { kind: "completed" };
	signalPosixProcessTree(child.pid, child, "SIGKILL");
	if (await waitForExit(group, treeKillTimeoutMs)) return { kind: "completed" };
	return {
		kind: "unproven",
		detail: `process group ${child.pid} was still alive ${killGraceMs + treeKillTimeoutMs}ms after SIGTERM`,
	};
}

export function describeCleanupOutcome(outcome: TreeCleanupOutcome): string {
	switch (outcome.kind) {
		case "completed":
			return "";
		case "unproven":
			return `; process-tree descendant exit unproven: ${outcome.detail}`;
		case "command-timed-out":
			return `; process-tree cleanup timed out: ${outcome.error.message}; direct-child fallback only, descendant exit unproven`;
		case "command-failed":
			return `; process-tree cleanup failed: ${outcome.error.message}; direct-child fallback only, descendant exit unproven`;
	}
}
