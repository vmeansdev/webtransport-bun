// Cert helpers for the wasm backend: generate a short-lived P-256 cert and turn
// its hash into a W3C `serverCertificateHashes` entry for browser clients.

import { E_INTERNAL, E_TLS, WebTransportError } from "../../shared/errors.js";
import { wasmTlsRefusalCode } from "../endpoint/endpoint-types.js";
import { invalidOption } from "../options-defaults.js";

/**
 * The slice of the raw wasm module the cert helpers call.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export interface WasmCertModule {
	wt_generate_cert(
		commonName: string,
		validityDays: number,
		notBeforeUnix: number,
	): string;
}

export interface GeneratedCert {
	certPem: string;
	keyPem: string;
	certDerBase64: string;
	hashBase64: string;
}

function base64ToBytes(b64: string): Uint8Array {
	const bin = atob(b64);
	const out = new Uint8Array(bin.length);
	for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
	return out;
}

/** Browsers accept a hash-pinned certificate valid for at most 14 days. */
function clampedValidityDays(days: number): number {
	return Math.min(14, Math.max(1, Math.floor(days)));
}

// All validity calculations use the same integer Unix seconds as the Rust
// generator, including the existing one-hour allowance for clock skew.
function certificateStartUnix(): number {
	return Math.floor(Date.now() / 1000) - 3600;
}

/** Generate a self-signed P-256 cert via the wasm backend. */
export function generateCert(
	wasm: WasmCertModule,
	commonName = "localhost",
	validityDays = 14,
	notBeforeUnix: number = certificateStartUnix(),
): GeneratedCert {
	if (typeof wasm?.wt_generate_cert !== "function") {
		throw invalidOption("wasm must supply wt_generate_cert");
	}
	if (typeof commonName !== "string" || commonName.length === 0) {
		throw invalidOption("commonName must be a non-empty string");
	}
	if (!Number.isFinite(validityDays)) {
		throw invalidOption("validityDays must be a finite number");
	}
	if (!Number.isSafeInteger(notBeforeUnix)) {
		throw invalidOption("notBeforeUnix must be an integer number of seconds");
	}
	let parsed: (Partial<GeneratedCert> & { error?: string }) | null;
	try {
		parsed = JSON.parse(
			wasm.wt_generate_cert(
				commonName,
				clampedValidityDays(validityDays),
				notBeforeUnix,
			),
		);
	} catch (cause) {
		throw new WebTransportError(
			E_INTERNAL,
			"E_INTERNAL: certificate generator failed",
			{ cause },
		);
	}
	if (typeof parsed?.error === "string") {
		const code = wasmTlsRefusalCode(parsed.error) ?? E_TLS;
		throw new WebTransportError(
			code,
			`${code}: cert generation failed: ${parsed.error}`,
		);
	}
	if (
		typeof parsed?.certPem !== "string" ||
		typeof parsed.keyPem !== "string" ||
		typeof parsed.certDerBase64 !== "string" ||
		typeof parsed.hashBase64 !== "string"
	) {
		throw new WebTransportError(
			E_INTERNAL,
			"E_INTERNAL: incomplete certificate generator result",
		);
	}
	return parsed as GeneratedCert;
}

/**
 * Build the `serverCertificateHashes` array a browser WebTransport client passes
 * to connect to a server using `cert`.
 */
export function serverCertificateHashes(
	cert: Pick<GeneratedCert, "hashBase64">,
): Array<{ algorithm: "sha-256"; value: Uint8Array }> {
	return [{ algorithm: "sha-256", value: base64ToBytes(cert.hashBase64) }];
}

const DAY_MS = 24 * 60 * 60 * 1000;
/** Longest delay `setTimeout` honours; larger values fire after 1 ms. */
const MAX_TIMER_MS = 2 ** 31 - 1;
const MIN_ROTATE_DELAY_MS = 1000;
const ROTATE_RETRY_DELAY_MS = 60 * 1000;

/**
 * Helper to manage the 14-day P-256 certificate rotation treadmill for wasm servers.
 * Generates a new certificate ahead of expiry and surfaces it for distribution.
 * A failed rotation is reported through `onError` (or `console.error`) and
 * retried after a short delay; it never stops the treadmill.
 *
 * @experimental Wasm engine internals; may change in a 1.x minor (docs/SPEC.md, "Experimental surfaces").
 */
export class WasmCertRotator {
	public currentCert: GeneratedCert;
	private timer: ReturnType<typeof setTimeout> | null = null;
	private stopped = false;
	private readonly effectiveValidityDays: number;

	constructor(
		private wasm: WasmCertModule,
		private commonName = "localhost",
		validityDays = 14,
		/** Callback invoked when a new cert is generated (for server update and hash redistribution). */
		private onRotate: (cert: GeneratedCert) => void,
		/** Called when generating or distributing a rotated cert throws; rotation is retried. */
		private onError?: (error: unknown) => void,
	) {
		if (!Number.isFinite(validityDays) || validityDays <= 0) {
			throw new RangeError("validityDays must be a finite number > 0");
		}
		// Mirror the Rust side: whole days, clamped to 1..=14.
		this.effectiveValidityDays = clampedValidityDays(validityDays);
		const startUnix = certificateStartUnix();
		this.currentCert = generateCert(
			this.wasm,
			this.commonName,
			this.effectiveValidityDays,
			startUnix,
		);
		this.schedule(this.rotationDelayMs(startUnix));
	}

	private rotationDelayMs(startUnix: number): number {
		const lifetime = this.effectiveValidityDays * DAY_MS;
		const expiresAt = startUnix * 1000 + lifetime;
		const margin = Math.min(2 * DAY_MS, lifetime / 4);
		return expiresAt - margin - Date.now();
	}

	private schedule(delayMs: number) {
		if (this.stopped) return;
		const delay = Math.min(
			MAX_TIMER_MS,
			Math.max(MIN_ROTATE_DELAY_MS, delayMs),
		);
		this.timer = setTimeout(() => this.rotate(), delay);
	}

	private rotate() {
		this.timer = null;
		if (this.stopped) return;
		const startUnix = certificateStartUnix();
		try {
			this.currentCert = generateCert(
				this.wasm,
				this.commonName,
				this.effectiveValidityDays,
				startUnix,
			);
			this.onRotate(this.currentCert);
		} catch (error) {
			this.reportError(error);
			this.schedule(ROTATE_RETRY_DELAY_MS);
			return;
		}
		// Time spent generating and distributing the certificate also consumes
		// its validity. schedule clamps an overdue deadline to a bounded delay.
		this.schedule(this.rotationDelayMs(startUnix));
	}

	private reportError(error: unknown) {
		if (this.onError) {
			try {
				this.onError(error);
				return;
			} catch {
				// Fall through so the original failure is not swallowed.
			}
		}
		console.error("WasmCertRotator: certificate rotation failed:", error);
	}

	/** Stop the rotation timer. */
	stop() {
		this.stopped = true;
		if (this.timer) {
			clearTimeout(this.timer);
			this.timer = null;
		}
	}
}
