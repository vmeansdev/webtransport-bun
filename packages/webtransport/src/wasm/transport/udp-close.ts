import {
	E_BACKPRESSURE_TIMEOUT,
	E_INTERNAL,
	WebTransportError,
} from "../../shared/errors.js";
import type { UdpTransport } from "./wasm-relay.js";

export const UDP_CLOSE_TIMEOUT_MS = 5_000;

/** Bound an owned transport operation, also observing a rejection after timeout. */
export async function boundedUdpClose(
	start: () => void | Promise<void>,
	ms: number,
	label: string,
): Promise<void> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	try {
		const timeout = new Promise<never>((_, reject) => {
			timer = setTimeout(
				() =>
					reject(
						new WebTransportError(
							E_BACKPRESSURE_TIMEOUT,
							`${E_BACKPRESSURE_TIMEOUT}: ${label} timed out after ${ms}ms`,
						),
					),
				ms,
			);
		});
		await Promise.race([start(), timeout]);
	} catch (error) {
		if (
			error instanceof WebTransportError &&
			(error.code === E_BACKPRESSURE_TIMEOUT || error.code === E_INTERNAL)
		)
			throw error;
		const detail = error instanceof Error ? error.message : String(error);
		throw new WebTransportError(
			E_INTERNAL,
			`${E_INTERNAL}: ${label} failed: ${detail}`,
			{ cause: error },
		);
	} finally {
		clearTimeout(timer);
	}
}

export function closeUdpTransport(
	udp: UdpTransport,
	drain = false,
): Promise<void> {
	return boundedUdpClose(
		() => udp.close?.({ drain }),
		UDP_CLOSE_TIMEOUT_MS,
		"UDP transport close",
	);
}
