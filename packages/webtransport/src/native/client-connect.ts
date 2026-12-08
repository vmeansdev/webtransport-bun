import {
	E_HANDSHAKE_TIMEOUT,
	E_UNSUPPORTED_ARGUMENT,
	WebTransportError,
} from "../errors.js";
import type {
	CloseInfo,
	ErrorCode,
	WebTransportCongestionControl,
} from "../types.js";
import {
	createW3CMappedError as createMappedError,
	normalizeW3CBrowserName as normalizeToBrowserName,
} from "../w3c-client-options.js";
import { getNativeOrThrow } from "./addon.js";
import type {
	NativeClientSessionEvent,
	NativeConnectOnlyAddon,
	NativeLogEvent,
	NativeSessionHandle,
} from "./addon-types.js";
import { NativeClientSession } from "./client-session.js";
import {
	connectRaceMessage,
	shouldSuppressInsecureSkipVerifyWarning,
	toWebTransportError,
	warnIfLeakyBunRuntime,
} from "./error-helpers.js";
import {
	assertClientBooleanOptions,
	assertClientOptionKeys,
} from "./option-keys.js";
import type { ClientOptions } from "./types-client-options.js";
import { DEFAULT_LIMITS, type LogEvent } from "./types-limits.js";
import type { ClientSession } from "./types-session.js";
import { callUserLog, nativeLogForwarder } from "./user-log.js";
import {
	mapServerCertificateHashes,
	validateClientOptions,
	validateConnectUrl,
} from "./validate-client.js";
import {
	validateLimitsShape,
	validateQpackOptions,
} from "./validate-limits.js";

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
): Promise<ClientSession> {
	return new Promise<ClientSession>((resolve, reject) => {
		const closedResolvers = new Map<string, (info: CloseInfo) => void>();
		// Closes that arrive before the session is handed to JavaScript, so a
		// connect that loses that race can still report why it closed.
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
					// The session closed before JavaScript could take it, e.g. a
					// server at maxSessions closing it with E_LIMIT_EXCEEDED.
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
				let closedResolve!: (info: CloseInfo) => void;
				const closedPromise = new Promise<CloseInfo>((r) => {
					closedResolve = r;
				});
				closedResolvers.set(handle.id, closedResolve);
				settleResolve(
					new NativeClientSession(
						handle as NativeSessionHandle,
						Promise.resolve(),
						closedPromise,
						strictW3CErrors,
						streamOpenWaitTimeoutMs,
					),
				);
			},
			onLog,
		);
	});
}

function mapClientTlsOptions(tls: ClientOptions["tls"]):
	| {
			insecureSkipVerify: boolean;
			caPem: string | undefined;
			serverName: string | undefined;
	  }
	| undefined {
	if (!tls) return undefined;
	return {
		insecureSkipVerify: tls.insecureSkipVerify ?? false,
		caPem: tls.caPem
			? typeof tls.caPem === "string"
				? tls.caPem
				: new TextDecoder().decode(tls.caPem)
			: undefined,
		serverName: tls.serverName,
	};
}

/** JSON identity payload the native 0-RTT vault keys client state by. */
function clientIdentityOptsJson(opts?: ClientOptions): string {
	return JSON.stringify({
		tls: mapClientTlsOptions(opts?.tls),
		serverCertificateHashes: mapServerCertificateHashes(
			opts?.serverCertificateHashes,
		),
	});
}

/**
 * Drain this process's in-memory 0-RTT tickets for a client identity
 * (optionally scoped to one server name) into an opaque vault. Returns a
 * token to pass to {@link importTicketVault}, or null when there is nothing
 * to export. Tokens reference live in-process state only — they are NOT
 * durable and mean nothing after a process restart.
 *
 * Only the identity fields of `opts` (`tls`, `serverCertificateHashes`) are
 * read. The other {@link ClientOptions} keys, `log` and `debug` included, are
 * accepted so the object passed to {@link connect} can be passed here too; they
 * do nothing here, and nothing is logged.
 */
export function exportTicketVault(
	opts?: ClientOptions,
	serverName?: string,
): string | null {
	const native = getNativeOrThrow();
	assertClientOptionKeys(opts);
	assertClientBooleanOptions(opts);
	if (typeof native.exportZeroRttVault !== "function") return null;
	return native.exportZeroRttVault(
		clientIdentityOptsJson(opts),
		serverName ?? null,
	);
}

/**
 * Import a vault previously produced by {@link exportTicketVault} into a
 * client identity's ticket store. Consumes the token; returns false when the
 * token is unknown or already used. Reads `opts` as {@link exportTicketVault}
 * does: identity fields only, nothing logged.
 */
export function importTicketVault(
	token: string,
	opts?: ClientOptions,
): boolean {
	const native = getNativeOrThrow();
	assertClientOptionKeys(opts);
	assertClientBooleanOptions(opts);
	if (typeof native.importZeroRttVault !== "function") return false;
	return native.importZeroRttVault(clientIdentityOptsJson(opts), token);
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
	);
	sessionCongestionControl.set(session, opts?.congestionControl ?? "default");
	return session;
}

/** The congestion control each connected session was opened with. */
export const sessionCongestionControl = new WeakMap<
	ClientSession,
	WebTransportCongestionControl
>();
