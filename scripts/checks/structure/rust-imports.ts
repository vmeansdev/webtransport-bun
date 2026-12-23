// Consume Rust use trees after comments and literals have been removed.
// Keep source paths separate from local aliases, including grouped renames.
type Binding = { path: string; local: string };

export function rustImports(code: string): Binding[] {
	const bindings: Binding[] = [];
	for (const [, tree] of code.matchAll(
		/\b(?:use|extern\s+crate)\s+([^;]+);/g,
	)) {
		const tokens = tree?.match(/\w+|::|[{},*]/g) ?? [];
		const parents: string[][] = [];
		let path: string[] = [];
		let alias: string | undefined;
		function finish() {
			const name =
				path.length > (parents.at(-1)?.length ?? 0) ? path.at(-1) : undefined;
			if (name && name !== "self")
				bindings.push({ path: path.join("::"), local: alias ?? name });
			else if (name === "self" && path.length > 1)
				bindings.push({
					path: path.slice(0, -1).join("::"),
					local: alias ?? path.at(-2) ?? "",
				});
			path = [...(parents.at(-1) ?? [])];
			alias = undefined;
		}
		for (let i = 0; i < tokens.length; i++) {
			const token = tokens[i];
			if (!token || token === "::") continue;
			if (token === "{") parents.push([...path]);
			else if (token === "as") alias = tokens[++i];
			else if (token === ",") finish();
			else if (token === "}") {
				finish();
				parents.pop();
				path = [];
			} else path.push(token);
		}
		finish();
	}
	return bindings;
}

export function containsNapiWrapper(code: string): boolean {
	const imports = rustImports(code);
	if (/#\s*\[\s*(?:napi_derive\s*::\s*)?napi\b/.test(code)) return true;
	if (/\bnapi\s*::\s*(?:bindgen_prelude\s*::\s*)?Env\b/.test(code)) return true;
	if (
		imports.some(
			({ path }) =>
				path === "napi::Env" || path === "napi::bindgen_prelude::Env",
		)
	)
		return true;
	for (const { path, local } of imports) {
		if (!/^\w+$/.test(local)) continue;
		if (
			(path === "napi" || path === "napi::bindgen_prelude") &&
			new RegExp(`\\b${local}\\s*::\\s*Env\\b`).test(code)
		)
			return true;
		if (
			path === "napi_derive::napi" &&
			new RegExp(`#\\s*\\[\\s*${local}\\b`).test(code)
		)
			return true;
	}
	// Preserve the bare Env binding rule for partial snippets, without
	// confusing an explicitly local type with the N-API environment.
	return (
		!/\b(?:struct|enum|type|trait)\s+Env\b/.test(code) &&
		/\b\w+\s*:\s*(?:&\s*(?:mut\s+)?)?Env\b/.test(code)
	);
}
