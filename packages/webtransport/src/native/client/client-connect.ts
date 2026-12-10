import {
	E_HANDSHAKE_TIMEOUT,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../../shared/errors.js";
import type {
	CloseInfo,
	ErrorCode,
	WebTransportCongestionControl,
} from "../../shared/types.js";
import { callUserLog } from "../../shared/user-log.js";
import {
	createW3CMappedError as createMappedError,
	normalizeW3CBrowserName as normalizeToBrowserName,
} from "../../shared/options/w3c-client-options.js";
import { getNativeOrThrow } from "../addon.js";
import type {
	NativeClientSessionEvent,
	NativeConnectOnlyAddon,
	NativeLogEvent,
	NativeSessionHandle,
} from "../addon-types.js";
import { NativeClientSession } from "../session/client-session.js";
import { mapClientTlsOptions } from "./client-tickets.js";
import {
	connectRaceMessage,
	shouldSuppressInsecureSkipVerifyWarning,
	toWebTransportError,
	warnIfLeakyBunRuntime,
} from "../error-helpers.js";
import {
	assertClientBooleanOptions,
	assertClientOptionKeys,
} from "../options/option-keys.js";
import {
	type SessionIdleOptions,
	sessionIdleOptions,
} from "../session/session-idle.js";
import type { ClientOptions } from "../types/types-client-options.js";
import { DEFAULT_LIMITS, type LogEvent } from "../types/types-limits.js";
import type { ClientSession } from "../types/types-session.js";
import { nativeLogForwarder } from "../user-log.js";
import {
	mapServerCertificateHashes,
	validateClientOptions,
	validateConnectUrl,
} from "../options/validate-client.js";
import {
	validateLimitsShape,
	validateQpackOptions,
} from "../options/validate-limits.js";

/** @internal */
export function connectWithNative(
	native: NativeConnectOnlyAddon,
	url: string,
	optsJson: string,
	handshakeTimeout: number,
	strictW3CErrors?: boolean,
	streamOpenWaitTimeoutMs = DEFAULT_LIMITS.backpressureTimeoutMs,
	setTimer: (cb: () => void, ms: number) => any = (cb, ms) =>
		setTimeout(cb, ms),
	clearTimer: (handle: any) => void = (handle) => clearTimeout(handle),
	onLog?: (events: NativeLogEvent[]) => void,
	idle?: SessionIdleOptions,
): Promise<ClientSession> {
	return new Promise<ClientSession>((resolve, reject) => {
		const closedResolvers = new Map<string, (info: CloseInfo) => void>();
		// The close and the connect result come on separate callbacks in no
		// fixed order; a close that arrives first waits here for its session.
		const earlyCloses = new Map<string, CloseInfo>();
		let settled = false;
		let timeoutHandle: any;

		const settleResolve = (session: ClientSession): void => {
			if (settled) return;
			settled = true;
			clearTimer(timeoutHandle);
			resolve(session);
		};

		const settleReject = (err: unknown): void => {
			if (settled) return;
			settled = true;
			clearTimer(timeoutHandle);
			reject(err);
		};

		const onClosed = (events: NativeClientSessionEvent[]) => {
			for (const evt of events) {
				if (evt.name === "session_closed" && evt.id != null) {
					const resolveClosed = closedResolvers.get(evt.id);
					closedResolvers.delete(evt.id);
					if (resolveClosed)
						resolveClosed({ code: evt.code, reason: evt.reason });
					else earlyCloses.set(evt.id, { code: evt.code, reason: evt.reason });
				}
			}
		};

		timeoutHandle = setTimer(() => {
			const msg = `E_HANDSHAKE_TIMEOUT: connect timed out after ${handshakeTimeout}ms`;
			const browserName =
				strictW3CErrors === true
					? (normalizeToBrowserName(E_HANDSHAKE_TIMEOUT as ErrorCode) ??
						undefined)
					: undefined;
			settleReject(
				new WebTransportError(
					E_HANDSHAKE_TIMEOUT as ErrorCode,
					msg,
					browserName ? { browserName } : undefined,
				),
			);
		}, handshakeTimeout);

		native.connect(
			url,
			optsJson,
			onClosed,
			(err: unknown, handleId?: string) => {
				if (err) {
					settleReject(toWebTransportError(err, strictW3CErrors));
					return;
				}
				if (handleId == null) {
					settleReject(
						toWebTransportError(
							new Error("E_INTERNAL: connect succeeded but no handle id"),
							strictW3CErrors,
						),
					);
					return;
				}
				const handle = native.takeClientSession(handleId);
				if (!handle) {
					// Not expected: the addon keeps an established session's handle
					// until it is taken, closed or not.
					settleReject(
						toWebTransportError(
							new Error(connectRaceMessage(earlyCloses.get(handleId))),
							strictW3CErrors,
						),
					);
					return;
				}
				if (settled) {
					try {
						handle.close?.(0, "late connect completion after timeout");
					} catch (closeErr) {
						const msg =
							closeErr instanceof Error ? closeErr.message : String(closeErr);
						console.warn(
							`[webtransport] late connect orphan cleanup failed: ${msg}`,
						);
					}
					return;
				}
				const earlyClose = earlyCloses.get(handle.id);
				earlyCloses.delete(handle.id);
				const closedPromise = earlyClose
					? Promise.resolve(earlyClose)
					: new Promise<CloseInfo>((r) => closedResolvers.set(handle.id, r));
				settleResolve(
					new NativeClientSession(
						handle as NativeSessionHandle,
						Promise.resolve(),
						closedPromise,
						strictW3CErrors,
						streamOpenWaitTimeoutMs,
						idle,
					),
				);
			},
			onLog,
		);
	});
}

/**
 * Connect to a WebTransport server (Node API).
 *
 * @param url - WebTransport URL (e.g. `https://host:port/path`).
 * @param opts - Optional TLS, limits, and logging. Limits default per {@link DEFAULT_LIMITS}.
 *   Use `tls.insecureSkipVerify: true` only for dev; emits a warning.
 * @returns Promise that resolves to ClientSession when handshake completes.
 * @throws WebTransportError with code `E_HANDSHAKE_TIMEOUT` if handshake exceeds `limits.handshakeTimeoutMs` (default 10s).
 * @throws WebTransportError with code `E_TLS` on TLS failure.
 *
 * @example
 * ```ts
 * const session = await connect("https://127.0.0.1:4433", {
 *   tls: { insecureSkipVerify: true },
 *   limits: { handshakeTimeoutMs: 5000 },
 * });
 * await session.ready;
 * await session.sendDatagram(new Uint8Array([1, 2, 3]));
 * session.close({ code: 1000, reason: "done" });
 * ```
 */
export async function connect(
	url: string,
	opts?: ClientOptions,
): Promise<ClientSession> {
	return connectNativeClient(url, opts, true);
}

/** @internal `connect()`, or with `rejectUnknownKeys` false the W3C constructor's connect. */
export async function connectNativeClient(
	url: string,
	opts: ClientOptions | undefined,
	rejectUnknownKeys: boolean,
): Promise<ClientSession> {
	warnIfLeakyBunRuntime();
	const native = getNativeOrThrow();
	if (rejectUnknownKeys) {
		assertClientOptionKeys(opts);
		assertClientBooleanOptions(opts);
	}
	validateConnectUrl(url, opts?.strictW3CErrors);
	validateClientOptions(opts, opts?.strictW3CErrors);
	if (opts?.enable0Rtt === true && opts.allowPooling === true) {
		// Pooling reuses live connections, while 0-RTT and its
		// has0Rtt/accepted0Rtt reporting are per handshake.
		throw createMappedError(
			E_UNSUPPORTED_ARGUMENT as ErrorCode,
			"E_UNSUPPORTED_ARGUMENT: enable0Rtt cannot be used with allowPooling=true",
			opts.strictW3CErrors,
		);
	}
	const serverCertificateHashes = mapServerCertificateHashes(
		opts?.serverCertificateHashes,
	);
	const userLog = opts?.log;
	if (
		opts?.tls?.insecureSkipVerify === true &&
		(userLog !== undefined || !shouldSuppressInsecureSkipVerifyWarning())
	) {
		const warning: LogEvent = {
			level: "warn",
			msg: "tls.insecureSkipVerify is enabled — dev only, never use in production",
		};
		if (userLog) callUserLog(userLog, warning);
		else console.warn(`[webtransport] ${warning.level}: ${warning.msg}`);
	}

	if (opts !== undefined) {
		validateQpackOptions(opts, opts.strictW3CErrors);
	}
	validateLimitsShape(opts?.limits, opts?.strictW3CErrors);
	const mergedLimits = { ...DEFAULT_LIMITS, ...opts?.limits };
	const tlsOpts = mapClientTlsOptions(opts?.tls);
	const optsJson = JSON.stringify({
		limits: mergedLimits,
		tls: tlsOpts,
		congestionControl: opts?.congestionControl,
		serverCertificateHashes: serverCertificateHashes,
		allowPooling: opts?.allowPooling,
		requireUnreliable: opts?.requireUnreliable,
		enable0Rtt: opts?.enable0Rtt,
		qpackMaxTableCapacity: opts?.qpackMaxTableCapacity,
		enableDynamicQpack: opts?.enableDynamicQpack,
		debug: opts?.debug === true,
	});

	const handshakeTimeout = mergedLimits.handshakeTimeoutMs;
	const session = await connectWithNative(
		native,
		url,
		optsJson,
		handshakeTimeout,
		opts?.strictW3CErrors,
		mergedLimits.backpressureTimeoutMs,
		undefined,
		undefined,
		userLog ? nativeLogForwarder(userLog) : undefined,
		sessionIdleOptions(mergedLimits, userLog, opts?.debug === true),
	);
	sessionCongestionControl.set(session, opts?.congestionControl ?? "default");
	return session;
}

/** The congestion control each connected session was opened with. */
export const sessionCongestionControl = new WeakMap<
	ClientSession,
	WebTransportCongestionControl
>();
