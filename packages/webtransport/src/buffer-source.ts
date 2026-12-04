/**
 * Bytes of a W3C `BufferSource` as a `Uint8Array`, without copying.
 *
 * Typed arrays and DataViews are read by their underlying bytes, never by
 * element value: `Buffer.from(new Uint16Array([0x0102]))` keeps the low byte of
 * each element and `Buffer.from(dataView)` is empty. A caller that needs to own
 * the bytes (anything queued or handed to native code) copies the result.
 *
 * A detached buffer reads as zero bytes. Strings, numbers and other values are
 * not byte sources and throw a `TypeError`.
 */
export function toUint8Array(source: unknown): Uint8Array {
	if (ArrayBuffer.isView(source)) {
		if (source.byteLength === 0) return new Uint8Array(0);
		return new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
	}
	if (
		source instanceof ArrayBuffer ||
		(typeof SharedArrayBuffer !== "undefined" &&
			source instanceof SharedArrayBuffer)
	) {
		return source.byteLength === 0 ? new Uint8Array(0) : new Uint8Array(source);
	}
	throw new TypeError(
		"chunk must be a BufferSource (ArrayBuffer, typed array or DataView)",
	);
}
