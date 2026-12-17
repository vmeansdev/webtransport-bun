export const testName = "soak lsof accepts live Darwin descriptors";
export const testArgs = [
	"test",
	"tools/load/soak-addon.test.ts",
	"-t",
	testName,
];
const outputLimit = 1024 * 1024;

export function validateResult(code: number, output: string) {
	if (code !== 0) throw Error("Darwin tooling command failed");
	if (output.includes("\x1b")) throw Error("unexpected color in test output");
	const results = [...output.matchAll(/^\((pass|fail|skip|todo)\) (.+)$/gm)];
	const result = results[0];
	if (
		results.length !== 1 ||
		result?.[1] !== "pass" ||
		!result?.[2]?.replace(/ \[[\d.]+(?:ms|s)\]$/, "").endsWith(" > " + testName)
	)
		throw Error("Darwin tooling named result missing");
	const counts = [
		...output.matchAll(/^\s*(\d+) (pass|fail|skip|todo)\s*$/gm),
	].map((m) => m[1] + " " + m[2]);
	if (counts.join(",") !== "1 pass,0 fail")
		throw Error("Darwin tooling counts invalid");
}

export async function collectCommand(
	command: string[],
	timeoutMs = 15000,
	forward?: (stream: "stdout" | "stderr", bytes: Uint8Array) => void,
) {
	const detached = process.platform !== "win32";
	const child = Bun.spawn(command, {
		stdin: "ignore",
		stdout: "pipe",
		stderr: "pipe",
		detached,
		env: { ...process.env, NO_COLOR: "1", FORCE_COLOR: "0" },
	});
	const readers: { cancel: () => Promise<void> }[] = [];
	function stop() {
		try {
			if (detached) process.kill(-child.pid, "SIGKILL");
			else child.kill("SIGKILL");
		} catch {
			try {
				child.kill("SIGKILL");
			} catch {}
		}
		for (const reader of readers) void reader.cancel().catch(() => {});
	}
	let timer: ReturnType<typeof setTimeout> | undefined;
	const deadline = new Promise<never>((_, reject) => {
		timer = setTimeout(() => {
			reject(Error("Darwin tooling timed out"));
			stop();
		}, timeoutMs);
	});
	async function read(
		stream: ReadableStream<Uint8Array>,
		name: "stdout" | "stderr",
	) {
		const reader = stream.getReader();
		readers.push(reader);
		const chunks: Uint8Array[] = [];
		let size = 0;
		try {
			while (true) {
				const part = await reader.read();
				if (part.done) break;
				size += part.value.length;
				if (size > outputLimit) {
					stop();
					throw Error("Darwin tooling output truncated");
				}
				forward?.(name, part.value);
				chunks.push(part.value);
			}
			return Buffer.concat(chunks).toString("utf8");
		} finally {
			reader.releaseLock();
		}
	}
	try {
		const [stdout, stderr, code] = await Promise.race([
			Promise.all([
				read(child.stdout, "stdout"),
				read(child.stderr, "stderr"),
				child.exited,
			]),
			deadline,
		]);
		return { stdout, stderr, code };
	} finally {
		clearTimeout(timer);
	}
}

if (import.meta.main) {
	if (process.platform !== "darwin")
		throw Error("Darwin tooling requires macOS");
	if (Bun.version !== "1.4.5" || !Bun.which("lsof"))
		throw Error("Darwin tooling prerequisites missing");
	const result = await collectCommand(
		[process.execPath, ...testArgs],
		15000,
		(stream, bytes) => {
			process[stream].write(bytes);
		},
	);
	validateResult(result.code, result.stdout + "\n" + result.stderr);
	console.log("Darwin tooling gate passed");
}
