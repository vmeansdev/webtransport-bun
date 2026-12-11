import { E_INVALID_ARGUMENT } from "../errors.js";
import { createW3CMappedError } from "./w3c-client-options.js";

/**
 * The one shape check every new options container uses (sink options and
 * framing, egressPacer, quicLb, reusePortSteering, limits, rateLimits).
 *
 * A container must be a plain object: an object literal, or an object whose
 * prototype is `null`. `null`, arrays, functions, boxed primitives and class
 * instances (Map, Date, ...) are rejected, never read as "omitted" or walked
 * for fields. Only `undefined` means "use the default", and callers check that
 * before calling this. Pure: no addon is loaded by importing it.
 */
export function isPlainOptionsObject(
	value: unknown,
): value is Record<string, unknown> {
	if (typeof value !== "object" || value === null) return false;
	const proto = Object.getPrototypeOf(value);
	return proto === Object.prototype || proto === null;
}

type MissingKeys<T, K extends readonly PropertyKey[]> = Exclude<
	keyof T,
	K[number]
>;

/**
 * The allowed keys of options type `T`, checked by tsc in both directions: a
 * listed key `T` does not have fails, and so does a key of `T` left out of the
 * list (the call then demands a second argument naming the missing keys). So
 * adding an option without allowing its key does not compile.
 *
 * @example const LIMIT_KEYS = optionKeys<LimitsOptions>()(["maxSessions", ...]);
 */
export function optionKeys<T>() {
	return <const K extends readonly (keyof T & string)[]>(
		keys: K,
		..._exhaustive: [MissingKeys<T, K>] extends [never]
			? []
			: [missingKeys: MissingKeys<T, K>]
	): K => keys;
}

/**
 * What is wrong with the first own enumerable string key of `value` that is
 * wrong, or `null` when none is: `unknown option "<path>.<key>"` for a key
 * `allowed` does not list, `<path>.<key> must not be null` for a listed key
 * set to `null`. A key set to `undefined` is still checked against `allowed`
 * (a misspelled option is wrong whatever its value), but is otherwise omitted:
 * only `undefined` or a missing key means "use the default". Anything but a
 * plain object is left to the caller's shape check.
 */
export function optionKeyError(
	value: unknown,
	allowed: readonly string[],
	path?: string,
): string | null {
	if (!isPlainOptionsObject(value)) return null;
	for (const [key, entry] of Object.entries(value)) {
		const keyPath = path === undefined ? key : `${path}.${key}`;
		if (!allowed.includes(key)) return `unknown option "${keyPath}"`;
		if (entry === null) return `${keyPath} must not be null`;
	}
	return null;
}

/**
 * Throw `E_INVALID_ARGUMENT: <path> must be an object` (`options` for the
 * options object itself) unless `value` is `undefined`, the default, or a
 * container ({@link isPlainOptionsObject}); `null` is `<path> must not be
 * null`, as for any other option.
 */
export function assertOptionsContainer(
	value: unknown,
	path?: string,
	strictW3CErrors?: boolean,
): void {
	if (value === undefined || isPlainOptionsObject(value)) return;
	throw createW3CMappedError(
		E_INVALID_ARGUMENT,
		`E_INVALID_ARGUMENT: ${path ?? "options"} must ${value === null ? "not be null" : "be an object"}`,
		strictW3CErrors,
	);
}

/**
 * {@link assertOptionsContainer} for a container that has no default, such as
 * a server's options and `tls`: `undefined` is refused too.
 */
export function assertRequiredContainer(value: unknown, path?: string): void {
	assertOptionsContainer(value === undefined ? [] : value, path);
}

/**
 * {@link assertOptionsContainer}, then throw `E_INVALID_ARGUMENT` for the
 * first key of `value` that `allowed` does not list or that is `null` (see
 * {@link optionKeyError}).
 */
export function assertKnownKeys(
	value: unknown,
	allowed: readonly string[],
	path?: string,
	strictW3CErrors?: boolean,
): void {
	assertOptionsContainer(value, path, strictW3CErrors);
	const error = optionKeyError(value, allowed, path);
	if (error !== null) {
		throw createW3CMappedError(
			E_INVALID_ARGUMENT,
			`E_INVALID_ARGUMENT: ${error}`,
			strictW3CErrors,
		);
	}
}

/**
 * Throw `E_INVALID_ARGUMENT: <path> must be a boolean` unless `value` is
 * `undefined` (the default) or a boolean. `1`, `"no"` and `null` are refused,
 * never coerced; `null` as `<path> must not be null`.
 */
export function assertBooleanOption(
	value: unknown,
	path: string,
	strictW3CErrors?: boolean,
): void {
	if (value === undefined || typeof value === "boolean") return;
	throw createW3CMappedError(
		E_INVALID_ARGUMENT,
		`E_INVALID_ARGUMENT: ${path} must ${value === null ? "not be null" : "be a boolean"}`,
		strictW3CErrors,
	);
}

/**
 * Throw `E_INVALID_ARGUMENT: <path> must be a function` unless `value` is a
 * function, or `undefined` when the callback is optional; `null` is `<path>
 * must not be null`.
 */
export function assertFunctionOption(
	value: unknown,
	path: string,
	required: boolean,
	strictW3CErrors?: boolean,
): void {
	if (typeof value === "function" || (value === undefined && !required)) return;
	throw createW3CMappedError(
		E_INVALID_ARGUMENT,
		`E_INVALID_ARGUMENT: ${path} must ${value === null ? "not be null" : "be a function"}`,
		strictW3CErrors,
	);
}

/** {@link assertKnownKeys} for every entry of an array option such as `tls.sni`. */
export function assertKnownEntryKeys(
	entries: unknown,
	allowed: readonly string[],
	path: string,
	strictW3CErrors?: boolean,
): void {
	if (!Array.isArray(entries)) return;
	entries.forEach((entry, i) => {
		assertKnownKeys(entry, allowed, `${path}[${i}]`, strictW3CErrors);
	});
}
