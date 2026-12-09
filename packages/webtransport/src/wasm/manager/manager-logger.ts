export type ManagerLogFn = (event: {
	type: string;
	[k: string]: unknown;
}) => void;

/** Optional structured ops logging for one endpoint. */
export class ManagerLogger {
	constructor(
		private logFn: ManagerLogFn | null = null,
		private debugLog = false,
	) {}

	set(log: ManagerLogFn | null, debug: boolean): void {
		this.logFn = log;
		this.debugLog = debug;
	}

	/** `debugFields` (session ids, peer addresses) are added only under `debug`. */
	emit(
		type: string,
		fields: Record<string, unknown> = {},
		debugFields?: Record<string, unknown>,
	): void {
		if (!this.logFn) return;
		// Only raw PEM material is sensitive here — derived hashes like
		// `defaultCertHashBase64` are already handed to clients for pinning,
		// so a naive "cert"/"key" substring match would over-redact them.
		const event = this.debugLog
			? { type, ...fields, ...debugFields }
			: {
					type,
					...Object.fromEntries(
						Object.entries(fields).filter(([k]) => !/pem$/i.test(k)),
					),
				};
		try {
			this.logFn(event);
		} catch {
			/* ignore logger failures */
		}
	}
}
