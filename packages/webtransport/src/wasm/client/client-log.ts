import { callUserLog, type LogEvent } from "../../shared/user-log.js";
import type { WasmSession } from "../session/session.js";

/**
 * A wasm client's log events (`log` / `debug` on `connectWasm`), the same
 * contract as native `connect()` (docs/SPEC.md, "Client log events"): the
 * same text, each kind at most once per session (a connect failure at most
 * once per connect), code-only text unless `debug`, and a throwing callback
 * reported on the console and otherwise ignored. The texts mirror
 * `crates/native/src/client_log.rs`.
 *
 * Every logger belongs to one connect call and its session, so connects that
 * share a pooled endpoint never see each other's events.
 */

export type ClientLogCallback = (event: LogEvent) => void;

const LATCH = {
	connectFailed: 1,
	streamLimitBidi: 1 << 1,
	streamLimitUni: 1 << 2,
	streamWriteTimeout: 1 << 3,
	sessionEnded: 1 << 4,
	streamsIdle: 1 << 5,
} as const;

type SessionFields = { sessionId: string; peerIp: string; peerPort: number };

/** The `E_*` code a message or error carries, as native's `caller_visible_code`. */
export function visibleCode(error: unknown): string {
	const code = (error as { code?: unknown } | null)?.code;
	if (typeof code === "string" && code.startsWith("E_")) return code;
	const message = error instanceof Error ? error.message : String(error);
	return /^E_[A-Z0-9_]+/.exec(message)?.[0] ?? "E_INTERNAL";
}

export class WasmClientLog {
	#fired = 0;
	#session: SessionFields | null = null;

	constructor(
		private readonly log: ClientLogCallback,
		private readonly debug: boolean,
		/** The server's `host:port`, named only with `debug`. */
		private readonly target: string,
	) {}

	/** A fresh logger, with fresh latches, for the session this connect made. */
	forSession(session: WasmSession, id: string): WasmClientLog {
		const logger = new WasmClientLog(this.log, this.debug, this.target);
		if (this.debug) {
			const peer = session.peer;
			logger.#session = { sessionId: id, peerIp: peer.ip, peerPort: peer.port };
		}
		return logger;
	}

	connectFailed(error: unknown): void {
		const message = error instanceof Error ? error.message : String(error);
		this.#emit(
			LATCH.connectFailed,
			"warn",
			this.debug
				? `connect failed to ${this.target}: ${message}`
				: `connect failed: ${visibleCode(error)}`,
		);
	}

	/** A local open refused at `maxStreamsPerSession{Bidi,Uni}`. */
	streamLimit(bidi: boolean): void {
		const key = bidi ? "maxStreamsPerSessionBidi" : "maxStreamsPerSessionUni";
		this.#emit(
			bidi ? LATCH.streamLimitBidi : LATCH.streamLimitUni,
			"warn",
			`limit exceeded: ${key} (E_LIMIT_EXCEEDED)`,
		);
	}

	streamWriteTimeout(): void {
		this.#emit(
			LATCH.streamWriteTimeout,
			"warn",
			"backpressure timeout: stream write (E_BACKPRESSURE_TIMEOUT)",
		);
	}

	/** The session reached a stream cap with idle streams (stream-idle.ts). */
	streamsIdle(msg: string): void {
		this.#emit(LATCH.streamsIdle, "warn", msg);
	}

	/** The session ended without a local close; `reason` is its close reason. */
	sessionEnded(reason: string | undefined): void {
		const rendered = renderSessionEnd(reason);
		if (rendered) this.#emit(LATCH.sessionEnded, ...rendered);
	}

	#emit(bit: number, level: LogEvent["level"], msg: string): void {
		if (this.#fired & bit) return;
		this.#fired |= bit;
		callUserLog(this.log, { level, msg, ...this.#session });
	}
}

function renderSessionEnd(
	reason: string | undefined,
): [LogEvent["level"], string] | null {
	const code = reason === undefined ? "" : visibleCode(new Error(reason));
	switch (code) {
		case "E_SESSION_IDLE_TIMEOUT":
			return ["info", "session closed: idle timeout (E_SESSION_IDLE_TIMEOUT)"];
		case "E_LIMIT_EXCEEDED":
		case "E_RATE_LIMITED":
			return ["warn", `session refused by the server: ${code}`];
		case "E_SERVER_CLOSING":
			return [
				"info",
				"session closed: the server is shutting down (E_SERVER_CLOSING)",
			];
		default:
			return null;
	}
}

/** `host:port` of a connect authority, for debug connect failures; path and query never. */
export function connectTarget(authority: string, peerAddr: string): string {
	let url: URL | null = null;
	try {
		url = new URL(
			authority.includes("://") ? authority : `https://${authority}`,
		);
	} catch {}
	const host = url?.hostname ?? authority;
	const peerPort = peerAddr.slice(peerAddr.lastIndexOf(":") + 1);
	return `${host}:${url?.port || peerPort || "443"}`;
}

const sessionLogs = new WeakMap<WasmSession, WasmClientLog>();

export function bindSessionLog(session: WasmSession, log: WasmClientLog): void {
	sessionLogs.set(session, log);
}

/** The logger of a client session whose connect passed `log`, if any. */
export function sessionLog(
	session: WasmSession | null | undefined,
): WasmClientLog | undefined {
	return session ? sessionLogs.get(session) : undefined;
}
