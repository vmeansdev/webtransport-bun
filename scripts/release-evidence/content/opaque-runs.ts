// ---------------------------------------------------------------------------
// Opaque runs

const ALPHABET = /[A-Za-z0-9+/=_-]/;
/** Shortest opaque run that is refused outside declared digest fields. */
export const OPAQUE_RUN_LENGTH = 24;

function charClass(char: string): number {
	if (char >= "a" && char <= "z") return 0;
	if (char >= "A" && char <= "Z") return 1;
	if (char >= "0" && char <= "9") return 2;
	return 3;
}

/** Character-class churn of encoded data: base64 and hex flip between
 * lower/upper/digit/symbol on a large share of positions; words, identifiers
 * and camelCase do not. */
function looksEncoded(joined: string): boolean {
	// Measured over letters and digits only: separators inside identifiers
	// (`x86_64-unknown-linux`) are not churn.
	const alnum = joined.replace(/[^A-Za-z0-9]/g, "");
	if (alnum.length < OPAQUE_RUN_LENGTH - 4) return false;
	let transitions = 0;
	for (let i = 1; i < alnum.length; i += 1)
		if (charClass(alnum[i] as string) !== charClass(alnum[i - 1] as string))
			transitions += 1;
	const churn = transitions / (alnum.length - 1);
	if (churn >= 0.25) return true;
	// Long hex (digests, ids) with both digits and letters.
	return (
		/^[0-9a-fA-F]+$/.test(alnum) &&
		/[0-9]/.test(alnum) &&
		/[a-fA-F]/.test(alnum)
	);
}

/** Gap between two words of natural language: one space, optionally after
 * sentence punctuation or before/after a bracket or quote. Any other run of
 * non-alphabet characters is ignorable to a permissive decoder
 * (`Buffer.from(text, "base64")` skips every one of them), so it joins the
 * chunks on either side into one run. */
const NATURAL_GAP = /^[,.;:!?)\]"'`]{0,2} ["'([`]?$/;

/** Window over the alphabet-only projection that is decoded and measured. */
const PROJECTION_WINDOW = 32;
/** Decoded bytes this printable are text someone encoded. */
const PRINTABLE_SHARE = 0.9;
/** Character-class churn of a projected window that only encoded data has
 * (base64 averages ~0.65, hex ~0.47) ... */
const PROJECTED_CHURN = 0.45;
/** ... when this share of its chunks are not words, numbers or hex literals.
 * Natural text (log lines with counters and addresses included) consists of
 * such tokens; base64 cut into short chunks mostly does not. */
const NON_WORD_SHARE = 0.3;

/** A token natural text is made of: a word (any case), a number with an
 * optional short unit (`31Mb`, `1.5s`), a word with a short numeric suffix
 * (`h3`, `node22`), or a 0x-prefixed hex literal. */
function wordlike(chunk: string): boolean {
	return chunk
		.split(/[+/=_-]+/)
		.filter((part) => part.length > 0)
		.every((part) =>
			/^(?:[A-Za-z]+|[0-9]+[A-Za-z]{0,3}|[A-Za-z]+[0-9]{1,3}|0x[0-9A-Fa-f]+)$/.test(
				part,
			),
		);
}

function churn(alnum: string): number {
	if (alnum.length < 2) return 0;
	let transitions = 0;
	for (let i = 1; i < alnum.length; i += 1)
		if (charClass(alnum[i] as string) !== charClass(alnum[i - 1] as string))
			transitions += 1;
	return transitions / (alnum.length - 1);
}

function printableShare(bytes: Uint8Array): number {
	if (bytes.length === 0) return 0;
	let printable = 0;
	for (const byte of bytes)
		if (
			(byte >= 0x20 && byte <= 0x7e) ||
			byte === 9 ||
			byte === 10 ||
			byte === 13
		)
			printable += 1;
	return printable / bytes.length;
}

/** Whether some alignment of `projection` decodes (base64 or hex) to mostly
 * printable text. */
function decodesToText(projection: string): boolean {
	const b64 = projection
		.replace(/=/g, "")
		.replace(/-/g, "+")
		.replace(/_/g, "/");
	for (let offset = 0; offset < 4; offset += 1) {
		const usable = b64.slice(offset);
		const chars = usable.slice(0, usable.length - (usable.length % 4));
		if (chars.length < 24) continue;
		if (printableShare(Buffer.from(chars, "base64")) >= PRINTABLE_SHARE)
			return true;
	}
	if (/^[0-9a-fA-F]+$/.test(projection))
		for (let offset = 0; offset < 2; offset += 1) {
			const usable = projection.slice(offset);
			const chars = usable.slice(0, usable.length - (usable.length % 2));
			if (chars.length < 24) continue;
			if (printableShare(Buffer.from(chars, "hex")) >= PRINTABLE_SHARE)
				return true;
		}
	return false;
}

/**
 * Why `text` contains an opaque run, or `undefined`. Fail closed against
 * encodings split up to defeat a scanner:
 *
 * 1. Chunks of the base64/hex alphabet separated by any run of other
 *    characters (`!`, `!!`, `.,:`, `  `, a newline, …) are one run unless the
 *    gap is a natural word gap (one space, with optional punctuation). A run
 *    of 24+ characters with the churn of encoded data is refused.
 * 2. The alphabet-only projection of the whole text — every gap removed,
 *    word gaps included, exactly what a permissive decoder sees — is scanned
 *    in windows: a window that decodes to mostly printable text, or that has
 *    the character-class churn only encoded data has, is refused.
 */
export function opaqueRunReason(text: string): string | undefined {
	const chunks: { chunk: string; gapBefore: string }[] = [];
	let chunk = "";
	let gap = "";
	for (const char of text) {
		if (ALPHABET.test(char)) {
			if (chunk === "") {
				chunks.push({ chunk: "", gapBefore: gap });
				gap = "";
			}
			chunk += char;
			(chunks[chunks.length - 1] as { chunk: string }).chunk = chunk;
		} else {
			chunk = "";
			gap += char;
		}
	}
	// 1. runs joined across every gap that is not a natural word gap
	let joined = "";
	const flush = (): string | undefined => {
		const found =
			joined.length >= OPAQUE_RUN_LENGTH && looksEncoded(joined)
				? `opaque run of ${joined.length} encoded-looking characters`
				: undefined;
		joined = "";
		return found;
	};
	for (const [index, { chunk: part, gapBefore }] of chunks.entries()) {
		if (index > 0 && NATURAL_GAP.test(gapBefore)) {
			const found = flush();
			if (found) return found;
		}
		joined += part;
	}
	const last = flush();
	if (last) return last;
	// 2. the projection a permissive decoder reconstructs
	const projection = chunks.map((c) => c.chunk).join("");
	if (projection.length < OPAQUE_RUN_LENGTH) return undefined;
	const windows =
		projection.length <= PROJECTION_WINDOW
			? [projection]
			: Array.from(
					{
						length: Math.floor((projection.length - PROJECTION_WINDOW) / 4) + 1,
					},
					(_, i) => projection.slice(i * 4, i * 4 + PROJECTION_WINDOW),
				);
	for (const window of windows)
		if (decodesToText(window))
			return "encoded text across separators (its alphabet-only projection decodes to printable text)";
	// Chunks joined across word gaps: refused when they do not read as
	// natural text (too many non-word tokens) and churn like encoded data.
	const parts = chunks.map((c) => c.chunk);
	for (let start = 0; start < parts.length; start += 1) {
		let joinedLength = 0;
		let end = start;
		while (end < parts.length && joinedLength < PROJECTION_WINDOW)
			joinedLength += (parts[end++] as string).length;
		if (joinedLength < OPAQUE_RUN_LENGTH) break;
		const span = parts.slice(start, end);
		const nonWords = span.filter((part) => !wordlike(part)).length;
		const alnum = span.join("").replace(/[^A-Za-z0-9]/g, "");
		if (
			nonWords / span.length >= NON_WORD_SHARE &&
			churn(alnum) >= PROJECTED_CHURN
		)
			return "encoded-looking characters across separators";
	}
	return undefined;
}
