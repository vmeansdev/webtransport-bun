// Only run in a disposable diagnostic checkout. Neither the teardown tests
// nor the survey should load this build. No new N-API exports.
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";

const source = "crates/native/src/promise_napi.rs";
let text = readFileSync(source, "utf8");
assert(!text.includes("WT_TS_FN_"));
for (const [needle, event] of [
	["    Ok(Settler { tsfn, gone })", "CREATE"],
	[
		"    let gone = unsafe { Arc::from_raw(data.cast_const().cast::<Mutex<bool>>()) };",
		"FINALIZE",
	],
]) {
	assert.equal(text.split(needle).length, 2, needle);
	text = text.replace(needle, `    eprintln!("WT_TS_FN_${event}");\n${needle}`);
}
if (process.argv[2] !== "--check") writeFileSync(source, text);
