// Finds attributes in Rust source without being fooled by comments, strings
// or char literals, so a doc comment that mentions `#[allow]` is not a hit and
// a real attribute split over several lines is.

export type Attribute = {
	/** Text between the brackets, whitespace-collapsed. */
	body: string;
	inner: boolean;
	line: number;
	/** Offset just past the closing bracket. */
	end: number;
};

function skipString(src: string, i: number): number {
	// i is on the opening quote of a normal (or byte) string.
	for (let j = i + 1; j < src.length; j++) {
		if (src[j] === "\\") j++;
		else if (src[j] === '"') return j + 1;
	}
	return src.length;
}

function rawStringAt(src: string, i: number): number | undefined {
	// r"..", r#".."#, br#".."# — returns the offset past the literal.
	let j = i;
	if (src[j] === "b") j++;
	if (src[j] !== "r") return undefined;
	j++;
	let hashes = 0;
	while (src[j] === "#") {
		hashes++;
		j++;
	}
	if (src[j] !== '"') return undefined;
	const close = `"${"#".repeat(hashes)}`;
	const end = src.indexOf(close, j + 1);
	return end < 0 ? src.length : end + close.length;
}

function charLiteralEnd(src: string, i: number): number | undefined {
	// 'x', '\n', '\u{..}', b'x'. A lifetime ('a) has no closing quote.
	if (src[i + 1] === "\\") {
		const close = src.indexOf("'", i + 2);
		return close < 0 ? undefined : close + 1;
	}
	const cp = src.codePointAt(i + 1);
	if (cp === undefined) return undefined;
	const width = cp > 0xffff ? 2 : 1;
	return src[i + 1 + width] === "'" ? i + 2 + width : undefined;
}

function identBoundary(src: string, i: number): boolean {
	return i === 0 || !/[A-Za-z0-9_]/.test(src[i - 1] ?? "");
}

/** Offset past the next comment or literal starting at i, or undefined. */
function skipNonCode(src: string, i: number): number | undefined {
	const c = src[i];
	if (c === "/" && src[i + 1] === "/") {
		const nl = src.indexOf("\n", i);
		return nl < 0 ? src.length : nl;
	}
	if (c === "/" && src[i + 1] === "*") {
		let depth = 1;
		let j = i + 2;
		while (j < src.length && depth > 0) {
			if (src[j] === "/" && src[j + 1] === "*") {
				depth++;
				j += 2;
			} else if (src[j] === "*" && src[j + 1] === "/") {
				depth--;
				j += 2;
			} else j++;
		}
		return j;
	}
	if ((c === "r" || c === "b") && identBoundary(src, i)) {
		const raw = rawStringAt(src, i);
		if (raw !== undefined) return raw;
		if (c === "b" && src[i + 1] === '"') return skipString(src, i + 1);
		if (c === "b" && src[i + 1] === "'") return charLiteralEnd(src, i + 1);
	}
	if (c === '"') return skipString(src, i);
	if (c === "'") return charLiteralEnd(src, i);
	return undefined;
}

/** `src` with every comment and literal blanked, newlines and offsets kept,
 * so a search of it finds only code. */
export function codeOnly(src: string): string {
	let out = "";
	let i = 0;
	while (i < src.length) {
		const skipped = skipNonCode(src, i);
		if (skipped === undefined) {
			out += src[i];
			i++;
			continue;
		}
		out += src.slice(i, skipped).replace(/[^\n]/g, " ");
		i = skipped;
	}
	return out;
}

export function findAttributes(src: string): Attribute[] {
	const out: Attribute[] = [];
	let line = 1;
	let i = 0;
	const advance = (to: number) => {
		for (let k = i; k < to; k++) if (src[k] === "\n") line++;
		i = to;
	};
	while (i < src.length) {
		const skipped = skipNonCode(src, i);
		if (skipped !== undefined) {
			advance(skipped);
			continue;
		}
		if (src[i] !== "#") {
			advance(i + 1);
			continue;
		}
		let j = i + 1;
		const inner = src[j] === "!";
		if (inner) j++;
		while (/\s/.test(src[j] ?? "")) j++;
		if (src[j] !== "[") {
			advance(i + 1);
			continue;
		}
		const startLine = line;
		let depth = 0;
		let k = j;
		while (k < src.length) {
			const lit = skipNonCode(src, k);
			if (lit !== undefined) {
				k = lit;
				continue;
			}
			if (src[k] === "[") depth++;
			else if (src[k] === "]" && --depth === 0) break;
			k++;
		}
		const body = src
			.slice(j + 1, k)
			.replace(/\s+/g, " ")
			.trim();
		out.push({ body, inner, line: startLine, end: k + 1 });
		advance(Math.min(k + 1, src.length));
	}
	return out;
}

/** Splits `a, b(c, d), e = "x, y"` at top-level commas. */
export function splitArgs(text: string): string[] {
	const parts: string[] = [];
	let depth = 0;
	let start = 0;
	for (let i = 0; i < text.length; i++) {
		const lit = text[i] === '"' ? skipString(text, i) : undefined;
		if (lit !== undefined) {
			i = lit - 1;
			continue;
		}
		const c = text[i];
		if (c === "(" || c === "[" || c === "{") depth++;
		else if (c === ")" || c === "]" || c === "}") depth--;
		else if (c === "," && depth === 0) {
			parts.push(text.slice(start, i).trim());
			start = i + 1;
		}
	}
	const last = text.slice(start).trim();
	if (last) parts.push(last);
	return parts;
}

export type Meta = { path: string; args?: string[]; value?: string };

/** Parses `path`, `path = "v"` or `path(args)`. */
export function parseMeta(body: string): Meta {
	const m = /^([A-Za-z_][\w:]*)\s*(.*)$/s.exec(body.trim());
	if (!m) return { path: "" };
	const [, path = "", rest = ""] = m;
	if (rest.startsWith("(") && rest.endsWith(")"))
		return { path, args: splitArgs(rest.slice(1, -1)) };
	if (rest.startsWith("=")) return { path, value: rest.slice(1).trim() };
	return { path };
}

/** The attribute itself plus every attribute a `cfg_attr` would apply. */
export function effectiveMetas(body: string): Meta[] {
	const meta = parseMeta(body);
	if (meta.path !== "cfg_attr" || !meta.args) return [meta];
	return meta.args.slice(1).flatMap(effectiveMetas);
}
