import { E_INVALID_ARGUMENT, WebTransportError } from "../../shared/errors.js";
import { createW3CMappedError } from "../../shared/options/w3c-client-options.js";

const IPV4 = /^(0|[1-9]\d{0,2})(\.(0|[1-9]\d{0,2})){3}$/;

function isIpv4(host: string): boolean {
	return (
		IPV4.test(host) && host.split(".").every((part) => Number(part) <= 255)
	);
}

function isIpv6(host: string): boolean {
	if (!/^[0-9a-fA-F:.]+$/.test(host) || !host.includes(":")) return false;
	try {
		new URL(`http://[${host}]/`);
		return true;
	} catch {
		return false;
	}
}

/** `"127.0.0.1:4433"` or `"[::1]:4433"`, as the engine parses a socket address. */
export function isSocketAddress(value: unknown): boolean {
	if (typeof value !== "string") return false;
	const match = /^(?:\[([^\]]*)\]|([^:[\]]*)):(\d{1,5})$/.exec(value);
	if (!match || Number(match[3]) > 65_535) return false;
	return match[1] !== undefined ? isIpv6(match[1]) : isIpv4(match[2] ?? "");
}

/** `host` or `host:port`, with nothing a URL authority would add around it. */
function isAuthority(value: string): boolean {
	if (value.trim() !== value || value.length === 0 || /[/?#@\\\s]/.test(value))
		return false;
	try {
		return new URL(`https://${value}/`).hostname.length > 0;
	} catch {
		return false;
	}
}

/**
 * The connect target `connectWasm` dials, checked before anything is: the
 * engine reads `authority` as the TLS name and `:authority`, and `addr` and
 * `peerAddr` as socket addresses, and would otherwise accept junk, trap, or
 * fail later with `E_INTERNAL`.
 */
export function assertConnectTarget(
	authority: unknown,
	addr: unknown,
	peerAddr: unknown,
	strictW3CErrors?: boolean,
): void {
	const refuse = (message: string): WebTransportError =>
		createW3CMappedError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: ${message}`,
			strictW3CErrors,
		);
	if (typeof authority !== "string") throw refuse("authority must be a string");
	if (!isAuthority(authority)) {
		throw refuse(
			`authority must be a host or host:port such as "localhost:4433", got ${JSON.stringify(authority)}`,
		);
	}
	if (!isSocketAddress(addr) || !isSocketAddress(peerAddr)) {
		throw refuse(
			`addr and peerAddr must be socket addresses such as "127.0.0.1:4433" or "[::1]:4433", got ${JSON.stringify(addr)} and ${JSON.stringify(peerAddr)}`,
		);
	}
}
