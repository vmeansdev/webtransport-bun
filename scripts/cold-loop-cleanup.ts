import { spawn } from "node:child_process";

const PROCESS_TREE_TERM_GRACE_MS = 250;
const WINDOWS_TREE_KILL_TIMEOUT_MS = 2_000;

async function sleep(delayMs: number): Promise<void> {
	await new Promise<void>((resolve) => globalThis.setTimeout(resolve, delayMs));
}

async function runBoundedWindowsTreeKill(pid: number): Promise<void> {
	await new Promise<void>((resolvePromise) => {
		let killer: ReturnType<typeof spawn>;
		try {
			killer = spawn("taskkill", ["/pid", String(pid), "/t", "/f"], {
				stdio: "ignore",
				windowsHide: true,
			});
		} catch {
			resolvePromise();
			return;
		}

		let settled = false;
		let timer: ReturnType<typeof setTimeout> | undefined;
		const finish = () => {
			if (settled) return;
			settled = true;
			if (timer !== undefined) clearTimeout(timer);
			resolvePromise();
		};
		timer = setTimeout(() => {
			try {
				killer.kill("SIGKILL");
			} catch {
				// The taskkill process may already have exited.
			}
			killer.unref();
			finish();
		}, WINDOWS_TREE_KILL_TIMEOUT_MS);
		killer.once("error", finish);
		killer.once("close", finish);
	});
}

export async function killProcessTree(pid: number | undefined): Promise<void> {
	if (!pid) {
		return;
	}

	if (process.platform === "win32") {
		await runBoundedWindowsTreeKill(pid);
		return;
	}

	for (const signal of ["SIGTERM", "SIGKILL"] as const) {
		try {
			process.kill(-pid, signal);
		} catch {
			// runChild creates a process group; it may already be gone.
		}
		await sleep(PROCESS_TREE_TERM_GRACE_MS);
	}
}
