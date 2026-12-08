/**
 * Evidence content is allowlisted, not just scanned.
 *
 * Every proof kind in docs/release-claims.json lists the files its bundle may
 * contain (`proof.files`: a member-name glob and a content schema name). A
 * bundle member that matches no declared file is refused; a JSON member must
 * satisfy its schema exactly -- known keys only, recursively, with typed
 * values -- and a declared log/text member must match its line grammar.
 *
 * Strings are typed too. Free text is capped in length, restricted to
 * printable ASCII, and must not contain an opaque run: 24 or more characters
 * of base64/hex alphabet with the character-class churn of encoded data,
 * where chunks split by a single punctuation or whitespace character count as
 * one run (permissive decoders ignore such separators). Hashes and digests
 * are accepted only in fields declared as digests, with their exact lengths.
 *
 * The decode-and-rescan privacy scanner still runs over everything as defence
 * in depth; this module is what makes the set of publishable content finite.
 */

export type {
	ContentMember,
	DeclaredFile,
} from "./release-evidence/content/declared.ts";
export {
	contentProblems,
	globToRegExp,
} from "./release-evidence/content/declared.ts";
export {
	OPAQUE_RUN_LENGTH,
	opaqueRunReason,
} from "./release-evidence/content/opaque-runs.ts";
export {
	CONTENT_SCHEMA_NAMES,
	JSON_SCHEMAS,
	TEXT_SCHEMAS,
} from "./release-evidence/content/registry.ts";
export type {
	Schema,
	StringKind,
} from "./release-evidence/content/schema-builders.ts";
export { schemaProblems } from "./release-evidence/content/validate.ts";
