import { spawn } from "node:child_process";
import {
	describeCleanupOutcome,
	terminateCommandProcessTree,
	wait,
} from "./process-tree.ts";

const TAIL = 128 * 1024;
type Attempt = { code: number; output: string; unsafeToContinue: boolean };

function spawnAttempt(command: string[]) {
	return spawn(command[0]!, command.slice(1), {
		detached: process.platform !== "win32",
		stdio: ["ignore", "pipe", "pipe"] as const,
		windowsHide: true,
	});
}

// A test can exit while a descendant still holds its output descriptors.
// Keep the deadline armed until the child and both streams have finished.
export function runAttempt(
	command: string[],
	label: string,
	timeoutMs: number,
	pool: AbortController,
	terminate = terminateCommandProcessTree,
	start = spawnAttempt,
): Promise<Attempt> {
	const { signal } = pool;
	const started = performance.now();
	const failure = (message: string) => ({
		code: 1,
		output: `${label}: ${message}`,
		unsafeToContinue: false,
	});
	if (signal.aborted) return Promise.resolve(failure("pool stopped"));
	let child: ReturnType<typeof start>;
	try {
		child = start(command);
	} catch (error) {
		return Promise.resolve(failure(`spawn failed: ${error}`));
	}
	return new Promise((resolve) => {
		let settling = false;
		let exit: number | string | undefined;
		let stdout = "",
			stderr = "";
		let outDone = false,
			errDone = false;
		const state = () =>
			`${label} pid=${child.pid ?? "unknown"} elapsed=${Math.round(performance.now() - started)}ms exit=${exit ?? "pending"} stdout=${outDone ? "eof" : "open"} stderr=${errDone ? "eof" : "open"}`;
		const heartbeat = setInterval(
			() => {
				console.error(`test-parallel: outstanding ${state()}`);
			},
			Math.min(30_000, Math.max(100, Math.floor(timeoutMs / 2))),
		);
		const timer = setTimeout(() => {
			void stop("timeout");
		}, timeoutMs);
		const abort = () => {
			void stop("pool aborted");
		};
		signal.addEventListener("abort", abort, { once: true });
		function claim() {
			if (settling) return false;
			settling = true;
			clearInterval(heartbeat);
			clearTimeout(timer);
			signal.removeEventListener("abort", abort);
			return true;
		}
		function complete() {
			if (exit === undefined || !outDone || !errDone || !claim()) return;
			resolve({
				code: typeof exit === "number" ? exit : 1,
				output:
					(typeof exit === "string" ? `signal=${exit}\n` : "") +
					stdout +
					stderr,
				unsafeToContinue: false,
			});
		}
		async function stop(reason: string) {
			if (!claim()) return;
			const diagnostic = `test-parallel: ${reason} ${state()}`;
			console.error(diagnostic);
			let cleanup = "";
			try {
				// A reaped Windows PID is no longer a safe taskkill target.
				if (process.platform === "win32" && exit !== undefined) {
					cleanup = "; exited Windows parent, descendant exit unproven";
				} else if (child.pid !== undefined) {
					cleanup = describeCleanupOutcome(
						await terminate(child, 500, 3000, process.platform),
					);
				}
			} catch (error) {
				cleanup = `; cleanup unproven: ${error}`;
				try {
					if (exit === undefined) child.kill("SIGKILL");
				} catch {
					// Cleanup is already marked unproven.
				}
			}
			// Group exit alone cannot rule out a descendant that escaped
			// the group while retaining a pipe. Never retry over that owner.
			if (child.pid !== undefined && !cleanup) {
				const deadline = performance.now() + 500;
				while (
					(exit === undefined || !outDone || !errDone) &&
					performance.now() < deadline
				) {
					await wait(20);
				}
				if (exit === undefined || !outDone || !errDone) {
					cleanup = `; cleanup unproven after termination: ${state()}`;
				}
			}
			child.stdout.destroy();
			child.stderr.destroy();
			child.unref();
			if (cleanup) pool.abort();
			resolve({
				code: 1,
				output: `${diagnostic}${cleanup}\n${stdout}${stderr}`,
				unsafeToContinue: cleanup !== "",
			});
		}
		child.once("error", (e) => {
			void stop(`spawn/process failure: ${e.message}`);
		});
		child.once("exit", (code, sig) => {
			exit = code ?? sig ?? "unknown";
			complete();
		});
		child.stdout.setEncoding("utf8").on("data", (chunk: string) => {
			stdout = (stdout + chunk).slice(-TAIL);
		});
		child.stderr.setEncoding("utf8").on("data", (chunk: string) => {
			stderr = (stderr + chunk).slice(-TAIL);
		});
		child.stdout.once("end", () => {
			outDone = true;
			complete();
		});
		child.stderr.once("end", () => {
			errDone = true;
			complete();
		});
		for (const stream of [child.stdout, child.stderr]) {
			stream.once("error", (e) => {
				void stop(`pipe failure: ${e.message}`);
			});
		}
	});
}
