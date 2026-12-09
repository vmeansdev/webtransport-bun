import { opaqueRunReason } from "./opaque-runs.ts";
import type { Schema, StringKind } from "./schema-builders.ts";

/** No control characters; non-ASCII text (`…`, `—`) is fine. Logs may also
 * carry tabs and line breaks. */
function hasControl(value: string, allowLineBreaks: boolean): boolean {
	for (let i = 0; i < value.length; i += 1) {
		const code = value.charCodeAt(i);
		if (allowLineBreaks && (code === 9 || code === 10 || code === 13)) continue;
		if (code < 0x20 || code === 0x7f) return true;
	}
	return false;
}
const PRINTABLE = { test: (value: string) => !hasControl(value, false) };
const PRINTABLE_LINES = { test: (value: string) => !hasControl(value, true) };
const IDENT = /^[A-Za-z0-9 ._:@()+,=\-<>[\]#*?/]*$/;
const PATH = /^[A-Za-z0-9 ._/<>@+\-[\]~]*$/;
const SYMBOL = /^[A-Za-z0-9_$.:<>, &*()[\]{}'-]*$/;

function stringProblem(value: string, s: StringKind): string | undefined {
	switch (s.kind) {
		case "text":
			if (value.length > s.max) return `longer than ${s.max}`;
			if (!PRINTABLE.test(value)) return "non-printable characters";
			return opaqueRunReason(value);
		case "ident":
			if (value.length > s.max) return `longer than ${s.max}`;
			if (!IDENT.test(value)) return "characters outside the identifier set";
			return opaqueRunReason(value);
		case "path": {
			if (value.length > s.max) return `longer than ${s.max}`;
			if (!PATH.test(value)) return "characters outside the path set";
			// libFuzzer names corpus files by their sha1; that segment is exempt.
			const segments = value
				.split("/")
				.filter((seg) => !/^[0-9a-f]{40}$/.test(seg));
			return opaqueRunReason(segments.join(" "));
		}
		case "symbol":
			// Compiler-mangled names; charset-restricted and still decode-rescanned.
			if (value.length > s.max) return `longer than ${s.max}`;
			return SYMBOL.test(value)
				? undefined
				: "characters outside the symbol set";
		case "hex":
			return new RegExp(`^[0-9a-f]{${s.length}}$`).test(value)
				? undefined
				: `not ${s.length} lowercase hex characters`;
		case "hexRange":
			return new RegExp(`^[0-9a-f]{${s.min},${s.max}}$`).test(value)
				? undefined
				: `not ${s.min}..${s.max} lowercase hex characters`;
		case "base64": {
			const length = Math.ceil(s.bytes / 3) * 4;
			const pad = (3 - (s.bytes % 3)) % 3;
			return new RegExp(`^[A-Za-z0-9+/]{${length - pad}}={${pad}}$`).test(value)
				? undefined
				: `not base64 of ${s.bytes} bytes`;
		}
		case "pattern":
			return s.pattern.test(value) ? undefined : `not a ${s.label}`;
		case "literal":
			return s.values.includes(value) ? undefined : "not an allowed value";
		case "log": {
			if (value.length > s.maxBytes) return `longer than ${s.maxBytes}`;
			if (!PRINTABLE_LINES.test(value)) return "non-printable characters";
			const lines = value.split(/\r?\n/);
			for (const [index, line] of lines.entries()) {
				const reason = opaqueRunReason(line);
				if (reason) return `line ${index + 1}: ${reason}`;
			}
			// A decoder also joins chunks spread over several lines.
			return opaqueRunReason(value);
		}
	}
}

/** Problems of `value` against `schema`, as JSON pointers + reasons. Values
 * are never echoed. */
export function schemaProblems(
	value: unknown,
	schema: Schema,
	pointer = "",
): string[] {
	const at = pointer || "/";
	switch (schema.t) {
		case "object": {
			if (typeof value !== "object" || value === null || Array.isArray(value))
				return [`${at}: must be an object`];
			const problems: string[] = [];
			const record = value as Record<string, unknown>;
			// Own keys only: `in` would treat inherited names (constructor,
			// toString, __proto__) as declared and let their values through.
			for (const key of Object.keys(record))
				if (!Object.hasOwn(schema.props, key))
					problems.push(`${at}: unknown field (refused)`);
			for (const [key, child] of Object.entries(schema.props)) {
				if (!Object.hasOwn(record, key)) {
					if (!schema.optional?.includes(key))
						problems.push(`${at}: missing field ${key}`);
					continue;
				}
				problems.push(
					...schemaProblems(record[key], child, `${pointer}/${key}`),
				);
			}
			return problems;
		}
		case "map": {
			if (typeof value !== "object" || value === null || Array.isArray(value))
				return [`${at}: must be an object`];
			const entries = Object.entries(value as Record<string, unknown>);
			if (entries.length > schema.maxKeys) return [`${at}: too many entries`];
			const problems: string[] = [];
			for (const [key, child] of entries) {
				const allowed = Array.isArray(schema.keys)
					? (schema.keys as readonly string[]).includes(key)
					: (schema.keys as RegExp).test(key);
				if (!allowed) {
					problems.push(`${at}: field name not allowed (refused)`);
					continue;
				}
				problems.push(
					...schemaProblems(child, schema.value, `${pointer}/${key}`),
				);
			}
			return problems;
		}
		case "array": {
			if (!Array.isArray(value)) return [`${at}: must be an array`];
			if (value.length > schema.max)
				return [`${at}: more than ${schema.max} items`];
			return value.flatMap((item, index) =>
				schemaProblems(item, schema.items, `${pointer}/${index}`),
			);
		}
		case "string": {
			if (typeof value !== "string") return [`${at}: must be a string`];
			const problem = stringProblem(value, schema.s);
			return problem ? [`${at}: ${problem}`] : [];
		}
		case "number":
			return typeof value === "number" && Number.isFinite(value)
				? []
				: [`${at}: must be a number`];
		case "integer":
			return Number.isSafeInteger(value) ? [] : [`${at}: must be an integer`];
		case "boolean":
			return typeof value === "boolean" ? [] : [`${at}: must be a boolean`];
		case "null":
			return value === null ? [] : [`${at}: must be null`];
		case "oneOf": {
			const attempts = schema.of.map((option) =>
				schemaProblems(value, option, pointer),
			);
			if (attempts.some((problems) => problems.length === 0)) return [];
			return attempts.reduce((best, current) =>
				current.length < best.length ? current : best,
			);
		}
	}
}
