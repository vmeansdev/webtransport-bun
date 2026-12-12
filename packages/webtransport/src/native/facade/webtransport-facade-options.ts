import type { WebTransportCongestionControl } from "../../shared/types.js";
import {
	assertW3CDictionary,
	validateW3CWrapOptions,
} from "../../shared/options/w3c-client-options.js";
import { sessionCongestionControl } from "../client/client-connect.js";
import type {
	ClientOptions,
	WebTransportClientOptions,
	WebTransportWrapOptions,
} from "../types/types-client-options.js";
import { DEFAULT_LIMITS } from "../types/types-limits.js";
import type { ClientSession } from "../types/types-session.js";
import {
	mapToClientOptions,
	validateW3CConstructorUrl,
} from "../options/validate-client.js";

/** What a `WebTransport` facade runs with, whichever constructor built it. */
export type FacadeSettings = {
	configuredMaxDatagramSize: number;
	datagramsReadableType: "bytes" | "default";
	congestionControl: WebTransportCongestionControl;
	strictW3CErrors: boolean;
};

/**
 * `new WebTransport(url, options)`: the facade settings and the options to
 * connect with. Throws for an invalid URL or option before anything dials.
 */
export function urlFacadeSettings(
	url: string,
	options?: WebTransportClientOptions,
): FacadeSettings & { connectOptions: ClientOptions } {
	assertW3CDictionary(options);
	const strictW3CErrors = options?.strictW3CErrors ?? false;
	const settings = {
		configuredMaxDatagramSize:
			options?.limits?.maxDatagramSize ?? DEFAULT_LIMITS.maxDatagramSize,
		datagramsReadableType: options?.datagramsReadableType ?? "default",
		congestionControl: options?.congestionControl ?? "default",
		strictW3CErrors,
	};
	validateW3CConstructorUrl(url, strictW3CErrors);
	return { ...settings, connectOptions: mapToClientOptions(options) };
}

/**
 * `new WebTransport(session, options)`: the session is already connected, so
 * only facade options apply; its congestion control is the one it connected
 * with.
 */
export function wrapFacadeSettings(
	session: ClientSession,
	options?: WebTransportWrapOptions,
): FacadeSettings {
	validateW3CWrapOptions(options);
	return {
		configuredMaxDatagramSize: DEFAULT_LIMITS.maxDatagramSize,
		datagramsReadableType: options?.datagramsReadableType ?? "default",
		congestionControl: sessionCongestionControl.get(session) ?? "default",
		strictW3CErrors: options?.strictW3CErrors ?? false,
	};
}
