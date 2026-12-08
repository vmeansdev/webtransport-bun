import { TEXT_DECODER } from "./endpoint-types.js";

const EVENT = {
	CONNECTED: 1,
	SESSION_ESTABLISHED: 2,
	DATAGRAM: 3,
	CLOSED: 4,
	STREAM_OPENED: 5,
	STREAM_DATA: 6,
	STREAM_RESET: 7,
	STREAM_STOPPED: 8,
	SESSION_CLOSED: 9,
	SESSION_DRAINING: 10,
} as const;

function decodeVarintSafe(
	buf: Uint8Array,
	off: number,
): [number, number] | null {
	if (off >= buf.length) return null;
	const first = buf[off] ?? 0;
	const len = 1 << (first >> 6);
	if (off + len > buf.length) return null;
	let v = first & 0x3f;
	for (let i = 1; i < len; i++) v = v * 256 + (buf[off + i] ?? 0);
	return [v, off + len];
}

function decodeVarintBig(
	buf: Uint8Array,
	off: number,
): [bigint, number] | null {
	if (off >= buf.length) return null;
	const first = buf[off] ?? 0;
	const len = 1 << (first >> 6);
	if (off + len > buf.length) return null;
	let v = BigInt(first & 0x3f);
	for (let i = 1; i < len; i++) v = v * 256n + BigInt(buf[off + i] ?? 0);
	return [v, off + len];
}

function requireSafeSessionId(sessionId: bigint): bigint | null {
	if (sessionId < 0n || sessionId > BigInt(Number.MAX_SAFE_INTEGER)) {
		return null;
	}
	return sessionId;
}

export type DecodedWasmEvent =
	| { type: "connected"; conn: number }
	| { type: "session-established"; conn: number; sessionId: bigint }
	| {
			type: "datagram";
			conn: number;
			sessionId: bigint;
			payload: Uint8Array;
			hostToken?: number;
	  }
	| {
			type: "closed";
			conn: number;
			code: number;
			/** Engine's own explanation when it closed the connection; empty otherwise. */
			detail: string;
	  }
	| {
			type: "session-closed";
			conn: number;
			sessionId: bigint;
			code: number;
			/** Peer's WT_CLOSE_SESSION reason; empty when it sent none. */
			reason: string;
			/** Engine's own explanation when it closed the session; empty otherwise. */
			detail: string;
	  }
	| { type: "session-draining"; conn: number; sessionId: bigint }
	| {
			type: "stream-opened";
			conn: number;
			sessionId: bigint;
			stream: number;
			bidi: boolean;
	  }
	| {
			type: "stream-data";
			conn: number;
			stream: number;
			payload: Uint8Array;
			fin: boolean;
			hostToken?: number;
	  }
	| { type: "stream-reset"; conn: number; stream: number; code: number }
	| { type: "stream-stopped"; conn: number; stream: number; code: number }
	| { type: "unknown"; tag: number };

// Host-token recovery on failure: a malformed (null) or unknown-tag event
// cannot have its embedded host token released here. The token is the TRAILING
// varint of DATAGRAM/STREAM_DATA events, so its position is only known after a
// full successful parse — every failure path below fails before/at the token
// bytes (truncation) or on an unknown layout, and guessing a token from the
// tail risks releasing a DIFFERENT live reservation (worse than the leak). The
// in-tree Rust encoder only ever emits well-formed events, so this arm is pure
// defense-in-depth; a leak here implies encoder corruption/version skew and is
// reclaimed at endpoint close (release_all_host_tokens).
export function decodeWasmEvent(ev: Uint8Array): DecodedWasmEvent | null {
	const tag = ev[0];
	if (tag == null) return null;
	let off = 1;
	const connResult = decodeVarintSafe(ev, off);
	if (!connResult) return null;
	const [conn, nextOff] = connResult;
	off = nextOff;
	switch (tag) {
		case EVENT.CONNECTED:
			return { type: "connected", conn };
		case EVENT.SESSION_ESTABLISHED: {
			const sid = decodeVarintBig(ev, off);
			if (!sid) return null;
			const sessionId = requireSafeSessionId(sid[0]);
			if (sessionId == null) return null;
			return {
				type: "session-established",
				conn,
				sessionId,
			};
		}
		case EVENT.DATAGRAM: {
			const sid = decodeVarintBig(ev, off);
			if (!sid) return null;
			off = sid[1];
			const lenResult = decodeVarintSafe(ev, off);
			if (!lenResult) return null;
			let len: number;
			[len, off] = lenResult;
			if (off + len > ev.length) return null;
			const payload = ev.subarray(off, off + len);
			off += len;
			const hostTokenResult =
				off < ev.length ? decodeVarintSafe(ev, off) : null;
			if (off < ev.length && !hostTokenResult) return null;
			const hostToken = hostTokenResult?.[0];
			const sessionId = requireSafeSessionId(sid[0]);
			if (sessionId == null) return null;
			return {
				type: "datagram",
				conn,
				sessionId,
				payload,
				hostToken: hostToken && hostToken > 0 ? hostToken : undefined,
			};
		}
		case EVENT.CLOSED: {
			const codeResult = decodeVarintSafe(ev, off);
			if (!codeResult) return null;
			return {
				type: "closed",
				conn,
				code: codeResult[0],
				detail: decodeOptionalDetail(ev, codeResult[1]),
			};
		}
		case EVENT.SESSION_CLOSED: {
			const sid = decodeVarintBig(ev, off);
			if (!sid) return null;
			off = sid[1];
			const codeResult = decodeVarintSafe(ev, off);
			if (!codeResult) return null;
			let code: number;
			[code, off] = codeResult;
			const lenResult = decodeVarintSafe(ev, off);
			if (!lenResult) return null;
			let len: number;
			[len, off] = lenResult;
			if (off + len > ev.length) return null;
			const sessionId = requireSafeSessionId(sid[0]);
			if (sessionId == null) return null;
			return {
				type: "session-closed",
				conn,
				sessionId,
				code,
				reason: TEXT_DECODER.decode(ev.subarray(off, off + len)),
				detail: decodeOptionalDetail(ev, off + len),
			};
		}
		case EVENT.SESSION_DRAINING: {
			const sid = decodeVarintBig(ev, off);
			if (!sid) return null;
			const sessionId = requireSafeSessionId(sid[0]);
			if (sessionId == null) return null;
			return { type: "session-draining", conn, sessionId };
		}
		case EVENT.STREAM_OPENED: {
			const sid = decodeVarintBig(ev, off);
			if (!sid) return null;
			off = sid[1];
			const streamResult = decodeVarintSafe(ev, off);
			if (!streamResult) return null;
			let stream: number;
			[stream, off] = streamResult;
			if (off >= ev.length) return null;
			const sessionId = requireSafeSessionId(sid[0]);
			if (sessionId == null) return null;
			return {
				type: "stream-opened",
				conn,
				sessionId,
				stream,
				bidi: (ev[off] ?? 0) === 1,
			};
		}
		case EVENT.STREAM_DATA: {
			const streamResult = decodeVarintSafe(ev, off);
			if (!streamResult) return null;
			let stream: number;
			[stream, off] = streamResult;
			if (off >= ev.length) return null;
			const fin = (ev[off] ?? 0) === 1;
			off += 1;
			const lenResult = decodeVarintSafe(ev, off);
			if (!lenResult) return null;
			let len: number;
			[len, off] = lenResult;
			if (off + len > ev.length) return null;
			const payload = ev.subarray(off, off + len);
			off += len;
			const hostTokenResult =
				off < ev.length ? decodeVarintSafe(ev, off) : null;
			if (off < ev.length && !hostTokenResult) return null;
			const hostToken = hostTokenResult?.[0];
			return {
				type: "stream-data",
				conn,
				stream,
				payload,
				fin,
				hostToken: hostToken && hostToken > 0 ? hostToken : undefined,
			};
		}
		case EVENT.STREAM_RESET: {
			const streamResult = decodeVarintSafe(ev, off);
			if (!streamResult) return null;
			let stream: number;
			[stream, off] = streamResult;
			const codeResult = decodeVarintSafe(ev, off);
			if (!codeResult) return null;
			return { type: "stream-reset", conn, stream, code: codeResult[0] };
		}
		case EVENT.STREAM_STOPPED: {
			const streamResult = decodeVarintSafe(ev, off);
			if (!streamResult) return null;
			let stream: number;
			[stream, off] = streamResult;
			const codeResult = decodeVarintSafe(ev, off);
			if (!codeResult) return null;
			return {
				type: "stream-stopped",
				conn,
				stream,
				code: codeResult[0],
			};
		}
		default:
			return { type: "unknown", tag };
	}
}

// INVARIANT (double-release safety): the catch blocks below release the raw
// hostToken after a throwing callback that may itself have already released the
// same token (via a manager reservation, e.g. WasmStream._deliverData). That
// second release is a safe no-op ONLY because both releases run synchronously
// within this one dispatch: Rust reuses freed token ids, and only wt_poll_event
// processing allocates new ones, so nothing can interleave and rebind the id to
// a different live reservation between the two calls. Any change that defers
// either release (queueMicrotask, await, re-entrant pump) breaks this.

function decodeOptionalDetail(ev: Uint8Array, off: number): string {
	if (off >= ev.length) return "";
	const lenResult = decodeVarintSafe(ev, off);
	if (!lenResult) return "";
	const [len, start] = lenResult;
	if (start + len > ev.length) return "";
	return TEXT_DECODER.decode(ev.subarray(start, start + len));
}
