import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

// A health response from a different run must never satisfy readiness.
export async function startReference(
	binary: string,
	env: Record<string, string> = {},
) {
	const dir = mkdtempSync(join(tmpdir(), "wt-reference-"));
	try {
		const server = Bun.spawn([binary], {
			stdout: "ignore",
			stderr: "inherit",
			env: { ...process.env, ...env, WT_REFERENCE_READY_DIR: dir },
		});
		try {
			const file = join(dir, "ports");
			const deadline = Date.now() + 6000;
			while (!existsSync(file)) {
				if (
					server.exitCode !== null ||
					server.signalCode !== null ||
					Date.now() >= deadline
				)
					throw new Error("reference-server did not publish its ports");
				await Bun.sleep(20);
			}
			const ports = readFileSync(file, "utf8").split(" ").map(Number);
			if (
				ports.length !== 2 ||
				ports.some((p) => !Number.isInteger(p) || p < 1 || p > 65535)
			)
				throw new Error("invalid reference-server ports");
			const [quic, health] = ports;
			const base = `http://127.0.0.1:${health}`;
			const response = await fetch(base, { signal: AbortSignal.timeout(2000) });
			if (!response.ok) throw new Error("reference-server health check failed");
			return {
				server,
				url: `https://127.0.0.1:${quic}`,
				metricsUrl: base + "/metrics",
			};
		} catch (error) {
			server.kill("SIGKILL");
			await server.exited;
			throw error;
		}
	} finally {
		rmSync(dir, { recursive: true, force: true });
	}
}
