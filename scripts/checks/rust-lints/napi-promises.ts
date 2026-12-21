// The addon's promises settle only through promise_napi. napi-rs settles an
// `async fn` method's promise, and one from Env::spawn_future,
// execute_tokio_future or Env::create_deferred (JsDeferred), through a
// threadsafe function with no finalizer, and an `async fn(&self)` future
// borrows a handle the host finalizes at an environment's teardown: a Node
// worker terminated with such a call in flight aborts the whole process.
// AsyncTask settles through napi async work, a second path whose teardown
// nobody has reviewed, so it is refused too.
import { firstPartyFiles, read, report } from "./context.ts";
import { codeOnly, effectiveMetas, findAttributes } from "./rust-attrs.ts";

const NATIVE_SRC = "crates/native/src/";
const UNGUARDED =
	/\b(?:spawn_future|execute_tokio_future|create_deferred|JsDeferred|AsyncTask)\b/g;
// Qualifier order is `const? async? unsafe? safe? extern?`; `code` has the
// ABI literal blanked.
const ASYNC_FN =
	/^(?:pub(?:\s*\([^)]*\))?\s+)?(?:(?:const|default)\s+)*async\s+(?:(?:unsafe|safe|extern)\s+)*fn\b/;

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
	// Only this unshipped benchmark compares napi-rs promise overhead.
	// Pin both call sites to their function and opening statements. A moved,
	// removed or additional site requires a fresh review.
	const fanout = "tools/bench/mirror-send/fanout/src/lib.rs";
	const pending = new Set(["per_target_promise", "mirror_group_async"]);
	let napiItems = 0;
	for (const file of firstPartyFiles()) {
		if (
			(!file.startsWith(NATIVE_SRC) && !file.startsWith("tools/bench/")) ||
			!file.endsWith(".rs")
		)
			continue;
		const src = read(file);
		const code = codeOnly(src);
		for (const attr of findAttributes(src)) {
			const napi = effectiveMetas(attr.body).some(
				(m) => m.path === "napi" || m.path.endsWith("::napi"),
			);
			if (attr.inner || !napi) continue;
			napiItems++;
			if (ASYNC_FN.test(code.slice(itemStart(code, attr.end))))
				report(
					`${file}:${attr.line}`,
					"#[napi] async fn settles through napi-rs's unguarded threadsafe function and borrows a handle the host can finalize; return a promise from env.spawn_settled (promise_napi.rs) with a future that owns its state",
				);
		}
		for (const m of code.matchAll(UNGUARDED)) {
			if (
				file === fanout &&
				m[0] === "spawn_future" &&
				code.startsWith("spawn_future(async move {", m.index)
			) {
				const owner =
					/pub fn (\w+)\(env: Env,[^{}]*\) -> Result<JsObject> \{\s+let payload = Bytes::from\(data.as_ref\(\).to_vec\(\)\);\s+env\.$/.exec(
						code.slice(0, m.index),
					)?.[1];
				if (owner && pending.delete(owner)) continue;
			}
			report(
				`${file}:${lineAt(code, m.index)}`,
				m[0] === "AsyncTask"
					? "AsyncTask settles through napi async work, outside promise_napi; use env.spawn_settled (promise_napi.rs)"
					: `${m[0]} settles through napi-rs's unguarded threadsafe function; use env.spawn_settled (promise_napi.rs)`,
			);
		}
	}
	for (const name of pending)
		report(fanout, "missing reviewed bench-only spawn_future in " + name);
	return napiItems;
}
