import { withTimeout } from "./harness.js";

// The public API requires a nonzero port for reusePort. Bun.udpSocket
// cannot set SO_REUSEPORT, so bootstrap the group with a Python socket.
// Keep it bound until the synchronous native bind completes, then leave
// the group before a client can send traffic to the temporary member.
export async function joinFreshGroup<T>(bind: (port: number) => T): Promise<T> {
	const holder = Bun.spawn(
		[
			"python3",
			"-c",
			`
import os, select, socket, sys
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
    sock.bind(("0.0.0.0", 0))
    print(sock.getsockname()[1], flush=True)
    os.close(1)
    if not select.select([sys.stdin], [], [], 5)[0]:
        raise TimeoutError("reusePort handoff timed out")
`,
		],
		{ stdin: "pipe", stdout: "pipe", stderr: "inherit" },
	);
	try {
		const port = Number(
			await withTimeout(
				new Response(holder.stdout).text(),
				3000,
				"reusePort group bind",
			),
		);
		if (
			!Number.isInteger(port) ||
			port < 1 ||
			port > 65535 ||
			holder.exitCode !== null
		)
			throw new Error("reusePort group bind failed");
		return bind(port);
	} finally {
		holder.stdin.end();
		await withTimeout(holder.exited, 2000, "reusePort group handoff", {
			onTimeout: () => holder.kill(),
		});
	}
}
