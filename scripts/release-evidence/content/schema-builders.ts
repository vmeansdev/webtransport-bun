// ---------------------------------------------------------------------------
// Schemas

export type StringKind =
	| { kind: "text"; max: number }
	| { kind: "ident"; max: number }
	| { kind: "path"; max: number }
	| { kind: "symbol"; max: number }
	| { kind: "hex"; length: number }
	| { kind: "hexRange"; min: number; max: number }
	| { kind: "base64"; bytes: number }
	| { kind: "pattern"; pattern: RegExp; label: string }
	| { kind: "literal"; values: readonly string[] }
	| { kind: "log"; maxBytes: number };

export type Schema =
	| { t: "object"; props: Record<string, Schema>; optional?: readonly string[] }
	| {
			t: "map";
			keys: RegExp | readonly string[];
			value: Schema;
			maxKeys: number;
	  }
	| { t: "array"; items: Schema; max: number }
	| { t: "string"; s: StringKind }
	| { t: "number" }
	| { t: "integer" }
	| { t: "boolean" }
	| { t: "null" }
	| { t: "oneOf"; of: readonly Schema[] };

export const obj = (
	props: Record<string, Schema>,
	optional: readonly string[] = [],
): Schema => ({
	t: "object",
	props,
	optional,
});
export const arr = (items: Schema, max = 10_000): Schema => ({
	t: "array",
	items,
	max,
});
export const str = (s: StringKind): Schema => ({ t: "string", s });
export const text = (max = 200) => str({ kind: "text", max });
export const ident = (max = 128) => str({ kind: "ident", max });
export const path = (max = 512) => str({ kind: "path", max });
export const lit = (...values: string[]) => str({ kind: "literal", values });
export const num: Schema = { t: "number" };
export const int: Schema = { t: "integer" };
export const bool: Schema = { t: "boolean" };
export const nul: Schema = { t: "null" };
export const oneOf = (...of: Schema[]): Schema => ({ t: "oneOf", of });
export const nullable = (schema: Schema) => oneOf(schema, nul);
export const sha40 = str({ kind: "hex", length: 40 });
export const sha256 = str({ kind: "hex", length: 64 });
export const iso = str({
	kind: "pattern",
	pattern: /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,3})?Z$/,
	label: "ISO-8601 UTC timestamp",
});
export const log = (maxBytes = 1024 * 1024) => str({ kind: "log", maxBytes });
