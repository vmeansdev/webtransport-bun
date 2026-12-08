const IPV4_OCTET = "(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]\\d|\\d)";
const IPV4 = new RegExp(`^${IPV4_OCTET}(\\.${IPV4_OCTET}){3}$`);

/**
 * Whether `host` is an IP literal the native bind parser (Rust `IpAddr`)
 * accepts. IPv6 goes through the WHATWG URL host parser, so this stays usable
 * inside a Chromium Isolated Web App, where `node:net` does not exist; unlike
 * `node:net` `isIP` it refuses a zone id (`fe80::1%en0`), which `IpAddr` cannot
 * parse either.
 */
function isIpLiteral(host: string): boolean {
	if (IPV4.test(host)) return true;
	if (!host.includes(":") || /[^0-9a-fA-F:.]/.test(host)) return false;
	try {
		new URL(`http://[${host}]/`);
		return true;
	} catch {
		return false;
	}
}

/**
 * Validates a server `host` and returns it in the form the native bind parses:
 * an IPv4 or IPv6 literal, IPv6 brackets stripped. Returns an error message for
 * anything else, hostnames included: a hostname has no single bind address
 * (`localhost` resolves to `::1` first on macOS), and the native bind used to
 * fall back to `0.0.0.0` for any string it could not parse, exposing the server
 * on every interface. Both engines' `createServer` use it.
 */
export function normalizeBindHost(
	host: unknown,
	key = "host",
): { host: string } | { error: string } {
	if (typeof host !== "string") {
		return { error: `${key} must be a string IP address` };
	}
	const bare =
		host.startsWith("[") && host.endsWith("]") ? host.slice(1, -1) : host;
	if (!isIpLiteral(bare)) {
		return {
			error: `${key} must be an IPv4 or IPv6 address, got "${host}"; use "127.0.0.1" or "::1" for loopback, "0.0.0.0" for all IPv4 interfaces, or "::" for all interfaces (IPv4 and IPv6)`,
		};
	}
	return { host: bare };
}

/**
 * Why `port` is not a UDP port a server can bind, or `undefined` when it is:
 * an integer in `0..65535`, 0 asking the OS for an ephemeral one. The one rule
 * every server entry point applies.
 */
export function bindPortError(port: unknown, key = "port"): string | undefined {
	if (
		typeof port === "number" &&
		Number.isInteger(port) &&
		port >= 0 &&
		port <= 65535
	)
		return undefined;
	return `${key} must be an integer in 0..65535 (0 selects an ephemeral port), got ${String(port)}`;
}
