import { bindPortError, normalizeBindHost } from "../../shared/bind-host.js";
import {
	E_INVALID_ARGUMENT,
	E_TLS,
	WebTransportError,
} from "../../shared/errors.js";
import {
	isPlainOptionsObject,
	optionKeyError,
} from "../../shared/options/options.js";
import { quicLbOptionsError, quicLbOptionsToJson } from "../options/quic-lb.js";
import {
	assertPemArgument,
	assertSniEntriesArgument,
	decodePem,
	validateUnknownSniPolicy,
} from "../../shared/options/server-tls-args.js";
import type { ErrorCode } from "../../shared/types.js";
import { congestionControlError } from "../../shared/options/congestion-control.js";
import { createW3CMappedError as createMappedError } from "../../shared/options/w3c-client-options.js";
import {
	assertServerBooleanOptions,
	assertServerOptionKeys,
	REUSE_PORT_STEERING_OPTION_KEYS,
} from "../options/option-keys.js";
import {
	DEFAULT_LIMITS,
	DEFAULT_RATE_LIMITS,
	type LimitsOptions,
} from "../types/types-limits.js";
import type { ServerOptions } from "../types/types-server-options.js";
import type {
	ServerTlsSniEntry,
	ServerTlsUpdate,
	TlsOptions,
} from "../types/types-tls.js";
import {
	egressPacerOptionsError,
	validateLimitsShape,
	validateQpackOptions,
} from "../options/validate-limits.js";

/** @internal */
export function decodeSniEntries(entries: ServerTlsSniEntry[]) {
	return entries.map((entry) => ({
		serverName: entry.serverName,
		certPem: decodePem(entry.certPem),
		keyPem: decodePem(entry.keyPem),
	}));
}

/**
 * An omitted field stays out of the JSON, which is how native tells "keep"
 * from "clear".
 *
 * @internal
 */
export function tlsUpdateToJson(tls: ServerTlsUpdate): string {
	const given = tls as ServerTlsUpdate & {
		caPem?: string | Uint8Array;
	};
	return JSON.stringify({
		certPem: tls.certPem == null ? undefined : decodePem(tls.certPem),
		keyPem: tls.keyPem == null ? undefined : decodePem(tls.keyPem),
		caPem: given.caPem == null ? undefined : decodePem(given.caPem),
		unknownSniPolicy: tls.unknownSniPolicy,
		sni: tls.sni && decodeSniEntries(tls.sni),
		sniUpsert: tls.sniUpsert && decodeSniEntries(tls.sniUpsert),
		sniRemove: tls.sniRemove,
	});
}

/** @internal */
export function tlsConfigToJson(tls: TlsOptions): string {
	const certPem = decodePem(tls.certPem);
	const keyPem = decodePem(tls.keyPem);
	return JSON.stringify({
		certPem,
		keyPem,
		// The addon generates a certificate only when asked;
		// validateServerTlsOptions has already refused it where it is not allowed.
		selfSigned: certPem.trim() === "" && keyPem.trim() === "",
		caPem: decodePem(tls.caPem),
		unknownSniPolicy: tls.unknownSniPolicy,
		sni:
			tls.sni?.map((entry) => ({
				serverName: entry.serverName,
				certPem: decodePem(entry.certPem),
				keyPem: decodePem(entry.keyPem),
			})) ?? [],
	});
}

/** @internal */
export type BuiltServerConfig = {
	bindHost: string;
	mergedLimits: LimitsOptions;
	limitsJson: string;
	rateLimitsJson: string;
	serverOptsJson: string;
	tlsJson: string;
};

function validateServerTlsOptions(opts: ServerOptions): void {
	validateUnknownSniPolicy(opts.tls.unknownSniPolicy);
	assertPemArgument(opts.tls.certPem, "tls.certPem");
	assertPemArgument(opts.tls.keyPem, "tls.keyPem");
	assertPemArgument((opts.tls as TlsOptions).caPem, "tls.caPem");
	assertSniEntriesArgument(opts.tls.sni, "tls.sni");
	const certPem = decodePem(opts.tls.certPem);
	const keyPem = decodePem(opts.tls.keyPem);
	if ((certPem.trim().length === 0) !== (keyPem.trim().length === 0)) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: certPem and keyPem must both be set or both omitted",
		);
	}
	if (
		process.env.NODE_ENV === "production" &&
		opts.tls.allowSelfSigned !== true &&
		(certPem.trim().length === 0 || keyPem.trim().length === 0)
	) {
		throw new WebTransportError(
			E_TLS as ErrorCode,
			"E_TLS: empty certPem/keyPem is not allowed in production (set tls.allowSelfSigned=true to override)",
		);
	}
}

function validateReusePortSteering(opts: ServerOptions): void {
	if (opts.reusePortSteering !== undefined) {
		const steering = opts.reusePortSteering;
		const steeringError = (() => {
			if (!isPlainOptionsObject(steering)) {
				return "reusePortSteering must be an object";
			}
			const keyError = optionKeyError(
				steering,
				REUSE_PORT_STEERING_OPTION_KEYS,
				"reusePortSteering",
			);
			if (keyError !== null) return keyError;
			if (
				typeof steering.sockArrayPinPath !== "string" ||
				!steering.sockArrayPinPath.startsWith("/")
			) {
				return "reusePortSteering.sockArrayPinPath must be an absolute bpffs path";
			}
			if (
				!Number.isInteger(steering.key) ||
				steering.key < 0 ||
				steering.key > 0xffffffff
			) {
				return "reusePortSteering.key must be a non-negative 32-bit integer";
			}
			if (
				steering.attachProgPinPath !== undefined &&
				(typeof steering.attachProgPinPath !== "string" ||
					!steering.attachProgPinPath.startsWith("/"))
			) {
				return "reusePortSteering.attachProgPinPath must be an absolute bpffs path";
			}
			if (opts.reusePort !== true) {
				return "reusePortSteering requires reusePort: true";
			}
			if (opts.quicLb === undefined) {
				return (
					"reusePortSteering requires quicLb — without QUIC-LB CIDs every " +
					"packet falls back to the kernel hash and the steering program " +
					"steers nothing"
				);
			}
			return null;
		})();
		if (steeringError !== null) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: ${steeringError}`,
			);
		}
	}
}

/** @internal */
export function buildServerConfig(opts: ServerOptions): BuiltServerConfig {
	assertServerOptionKeys(opts);
	assertServerBooleanOptions(opts);
	// Only a 0-RTT session arrives before its handshake is confirmed, so
	// without 0-RTT the option would change nothing.
	if (opts.allowEarlySession === true && opts.enable0Rtt !== true) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: allowEarlySession requires enable0Rtt: true",
		);
	}
	const portError = bindPortError(opts.port);
	if (portError !== undefined) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: ${portError}`,
		);
	}
	validateServerTlsOptions(opts);
	const congestion = congestionControlError(opts.congestionControl);
	if (congestion !== null) {
		throw createMappedError(E_INVALID_ARGUMENT as ErrorCode, congestion);
	}
	validateQpackOptions(opts);
	const bindHost = normalizeBindHost(opts.host ?? "0.0.0.0");
	if ("error" in bindHost) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			`E_INVALID_ARGUMENT: ${bindHost.error}`,
		);
	}
	if (opts.reusePort === true && opts.port === 0) {
		throw createMappedError(
			E_INVALID_ARGUMENT as ErrorCode,
			"E_INVALID_ARGUMENT: reusePort requires an explicit port; port 0 asks the OS for a fresh ephemeral port per instance, so nothing shares a port",
		);
	}
	// Only an absent option means "default": an explicit `null` (or any other
	// wrong type) is rejected by the validators below, never read as omitted.
	if (opts.quicLb !== undefined) {
		const quicLbError = quicLbOptionsError(opts.quicLb);
		if (quicLbError !== null) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: ${quicLbError}`,
			);
		}
	}
	validateReusePortSteering(opts);
	if (opts.egressPacer !== undefined) {
		const pacerError = egressPacerOptionsError(opts.egressPacer);
		if (pacerError !== null) {
			throw createMappedError(
				E_INVALID_ARGUMENT as ErrorCode,
				`E_INVALID_ARGUMENT: ${pacerError}`,
			);
		}
	}
	validateLimitsShape(opts.limits);
	validateLimitsShape(opts.rateLimits, undefined, "rateLimits");
	const mergedLimits = { ...DEFAULT_LIMITS, ...opts.limits };
	const serverOptsJson = JSON.stringify({
		congestionControl: opts.congestionControl ?? "default",
		enable0Rtt: opts.enable0Rtt === true,
		allowEarlySession: opts.allowEarlySession === true,
		reusePort: opts.reusePort === true,
		...(opts.quicLb === undefined
			? {}
			: { quicLb: quicLbOptionsToJson(opts.quicLb) }),
		...(opts.reusePortSteering === undefined
			? {}
			: { reusePortSteering: opts.reusePortSteering }),
		...(opts.egressPacer === undefined
			? {}
			: {
					egressPacer: {
						pps: opts.egressPacer.pps,
						...(opts.egressPacer.clump === undefined
							? {}
							: { clump: opts.egressPacer.clump }),
						...(opts.egressPacer.queueMs === undefined
							? {}
							: { queueMs: opts.egressPacer.queueMs }),
					},
				}),
		...(opts.qpackMaxTableCapacity === undefined
			? {}
			: { qpackMaxTableCapacity: opts.qpackMaxTableCapacity }),
		...(opts.enableDynamicQpack === undefined
			? {}
			: { enableDynamicQpack: opts.enableDynamicQpack }),
	});
	return {
		bindHost: bindHost.host,
		mergedLimits,
		limitsJson: JSON.stringify(mergedLimits),
		rateLimitsJson: JSON.stringify({
			...DEFAULT_RATE_LIMITS,
			...opts.rateLimits,
		}),
		serverOptsJson,
		tlsJson: tlsConfigToJson(opts.tls),
	};
}
