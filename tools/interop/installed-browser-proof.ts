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
				!/\b(?:Chrome|Firefox|Edg)\//.test(userAgent)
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
