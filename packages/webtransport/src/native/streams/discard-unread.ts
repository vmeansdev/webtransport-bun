import { Readable } from "node:stream";
import { sessionClosedError } from "./stream-common.js";

/** Only for paused receive halves without a pending read (SPEC, Streams at session end). */
export function discardUnread(stream: Readable): void {
	let remaining = stream.readableLength;
	stream.destroy(sessionClosedError());
	// Destroy prevents refills but leaves bytes available to read(). A successful
	// read also emits data, even when paused. Leave all listeners in place.
	const own = Object.getOwnPropertyDescriptor(stream, "emit");
	const emit = stream.emit;
	const suppress = (event: string | symbol, ...args: unknown[]) =>
		event === "data" ? false : Reflect.apply(emit, stream, [event, ...args]);
	const target =
		own?.configurable === false || (!own && !Object.isExtensible(stream))
			? Object.create(stream)
			: stream;
	Object.defineProperty(target, "emit", {
		value: suppress,
		configurable: true,
		writable: true,
	});
	try {
		while (remaining > 0) {
			const before = stream.readableLength;
			Readable.prototype.read.call(target, Math.min(remaining, 1024 * 1024));
			const consumed = before - stream.readableLength;
			if (consumed <= 0) break;
			remaining -= consumed;
		}
	} finally {
		if (target === stream) {
			if (own) Object.defineProperty(stream, "emit", own);
			else Reflect.deleteProperty(stream, "emit");
		}
	}
}
