// The addon's promises settle only through promise_napi. napi-rs settles an
// `async fn` method's promise, and one from Env::spawn_future or
// execute_tokio_future, through a threadsafe function with no finalizer, and
// an `async fn(&self)` future borrows a handle the host finalizes at an
// environment's teardown: a Node worker terminated with such a call in
// flight aborts the whole process.
import { firstPartyFiles, read, report } from "./context.ts";
import { codeOnly, findAttributes, parseMeta } from "./rust-attrs.ts";

const NATIVE_SRC = "crates/native/src/";
const UNGUARDED = /\b(?:spawn_future|execute_tokio_future)\b/g;
const ASYNC_FN =
	/^(?:pub(?:\s*\([^)]*\))?\s+)?(?:(?:const|unsafe|default)\s+)*async\s+fn\b/;

/** Offset of the item an attribute ending at `pos` applies to: past
 * whitespace and any further attributes. `code` has no comments or
 * literals, so brackets balance. */
function itemStart(code: string, pos: number): number {
	let i = pos;
	for (;;) {
		while (/\s/.test(code[i] ?? "")) i++;
		if (code[i] !== "#" || code[i + 1] !== "[") return i;
		let depth = 0;
		for (i++; i < code.length; i++) {
			if (code[i] === "[") depth++;
			else if (code[i] === "]" && --depth === 0) break;
		}
		i++;
	}
}

function lineAt(code: string, offset: number): number {
	let line = 1;
	for (let i = 0; i < offset; i++) if (code[i] === "\n") line++;
	return line;
}

/** Returns how many #[napi] items were checked. */
export function checkNapiPromises(): number {
	let napiItems = 0;
	for (const file of firstPartyFiles()) {
		if (!file.startsWith(NATIVE_SRC) || !file.endsWith(".rs")) continue;
		const src = read(file);
		const code = codeOnly(src);
		for (const attr of findAttributes(src)) {
			const path = parseMeta(attr.body).path;
			if (attr.inner || (path !== "napi" && !path.endsWith("::napi"))) continue;
			napiItems++;
			if (ASYNC_FN.test(code.slice(itemStart(code, attr.end))))
				report(
					`${file}:${attr.line}`,
					"#[napi] async fn settles through napi-rs's unguarded threadsafe function and borrows a handle the host can finalize; return a promise from env.spawn_settled (promise_napi.rs) with a future that owns its state",
				);
		}
		for (const m of code.matchAll(UNGUARDED))
			report(
				`${file}:${lineAt(code, m.index)}`,
				`${m[0]} settles through napi-rs's unguarded threadsafe function; use env.spawn_settled (promise_napi.rs)`,
			);
	}
	return napiItems;
}
