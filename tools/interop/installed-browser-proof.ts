import { rm } from "node:fs/promises";

type Browser = "safari" | "firefox" | "chrome";

export function matchesInstalledBrowser(browser: Browser, userAgent: unknown) {
	if (typeof userAgent !== "string") return false;
	switch (browser) {
		case "chrome":
			return (
				/\b(?:Headless)?Chrome\/\d+/.test(userAgent) &&
				!/\bEdg\//.test(userAgent)
			);
		case "firefox":
			return /\bFirefox\/\d+/.test(userAgent);
		case "safari":
			return (
				/\bVersion\/\d+.*\bSafari\/\d+/.test(userAgent) &&
				!/\b(?:(?:Headless)?Chrome|Firefox|Edg)\//.test(userAgent)
			);
	}
}

// Independently pin the expected workloads. The page chooses its stimulus,
// so a matching result and requested size alone cannot establish coverage.
export function validInstalledOutcome(
	browser: Browser,
	check: string,
	outcome?: { ok: boolean; got: unknown },
) {
	if (outcome?.ok !== true) return false;
	const value = outcome.got;
	switch (check) {
		case "datagramEcho":
			return value === "Datagram echo test!";
		case "bidiEcho":
			return value === "Hello WebTransport from Bun!";
		case "uniEcho":
			return value === "Uni stream echo test!";
		case "reconnects":
			return value === 8;
	}
	if (!value || typeof value !== "object" || Array.isArray(value)) return false;
	const item = Object.fromEntries(Object.entries(value));
	switch (check) {
		case "serverClose":
			return item.closeCode === 4001 && item.reason === "interop-close";
		case "streamReset":
			return (
				item.errorName === "WebTransportError" &&
				(item.streamErrorCode === 211 ||
					(browser === "safari" && item.streamErrorCode === 0))
			);
		case "clientStreamsPastWindow":
			return (
				item.note === "complete" &&
				item.opened === 450 &&
				item.want === 450 &&
				(item.reopened === 0 ||
					(browser === "firefox" &&
						Number.isSafeInteger(item.reopened) &&
						item.reopened > 0 &&
						item.reopened <= 900))
			);
		case "serverUniBurst":
			return item.note === "complete" && item.got === 150 && item.want === 150;
		case "serverPush":
			return (
				item.note === "complete" &&
				item.got === 25165824 &&
				item.want === 25165824
			);
		default:
			return false;
	}
}

export function installedCertHash(body: unknown, runId: string) {
	if (!body || typeof body !== "object")
		throw Error("missing WASM health record");
	const { executionIdentity, instance, hashBase64 } = Object.fromEntries(
		Object.entries(body),
	);
	if (executionIdentity !== "wasm-under-bun")
		throw Error("wrong WASM execution identity");
	if (instance !== runId) throw Error("wrong WASM server instance");
	if (typeof hashBase64 !== "string" || hashBase64.length !== 44)
		throw Error("invalid WASM certificate pin");
	const decoded = Buffer.from(hashBase64, "base64");
	if (decoded.length !== 32 || decoded.toString("base64") !== hashBase64)
		throw Error("invalid WASM certificate pin");
	return hashBase64;
}

type FixtureChild = Pick<
	Bun.Subprocess,
	"exitCode" | "signalCode" | "kill" | "exited" | "send"
>;
async function waitForExit(child: FixtureChild, ms: number) {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		return await Promise.race([
			child.exited,
			new Promise<null>((resolve) => {
				timer = setTimeout(() => resolve(null), ms);
			}),
		]);
	} finally {
		if (timer !== undefined) clearTimeout(timer);
	}
}

export async function finishFixture(
	child: FixtureChild,
	role: "open" | "browser" | "server",
	ms = 5000,
	platform: NodeJS.Platform = process.platform,
) {
	const force = () => child.kill(platform === "win32" ? undefined : "SIGKILL");
	let failed = false;
	if (role !== "open") {
		if (child.exitCode !== null || child.signalCode !== null)
			throw Error(role + " exited before cleanup");
		try {
			if (role === "server") child.send("stop-installed-wasm");
			else child.kill();
		} catch {
			failed = true;
			force();
		}
	}
	const status = await waitForExit(child, ms);
	if (status === null) {
		force();
		const final = await waitForExit(child, ms);
		if (final === null) throw Error(role + " did not exit after force kill");
		throw Error(role + " exit timed out");
	}
	if (failed) throw Error(role + " shutdown request failed");
	if (role !== "browser" && status !== 0)
		throw Error(role + " exited with " + status);
}

export async function launchProfile(
	profile: string,
	launch: () => FixtureChild | Promise<FixtureChild>,
) {
	const remove = () => rm(profile, { recursive: true, force: true });
	let child: FixtureChild;
	try {
		child = await launch();
	} catch (error) {
		await remove();
		throw error;
	}
	return async () => {
		try {
			await finishFixture(child, "browser");
		} finally {
			// Do not remove the directory while its owner is still live.
			if (child.exitCode !== null || child.signalCode !== null) await remove();
		}
	};
}

export async function cleanupFixtures(
	actions: readonly (() => void | Promise<void>)[],
) {
	const results = await Promise.allSettled(
		actions.map((action) => Promise.resolve().then(action)),
	);
	const failures = results.flatMap((r) =>
		r.status === "rejected" ? [String(r.reason)] : [],
	);
	if (failures.length) throw Error(failures.join(", "));
}
