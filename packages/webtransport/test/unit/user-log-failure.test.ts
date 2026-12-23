import { expect, test } from "bun:test";
import { runChild } from "../helpers/child.js";

test("logger exceptions are isolated and warnings respect the import-time setting", async () => {
	const url = new URL("../../src/shared/user-log.ts", import.meta.url).href;
	for (const setting of ["0", "1"]) {
		const run = await runChild(
			`const {callUserLog}=await import(${JSON.stringify(url)});
let calls=0;
for(const failure of [Error("typed"),"plain"]){
callUserLog(()=>{calls++;throw failure},{level:"info",msg:"probe"});
}
report(calls);`,
			{ WEBTRANSPORT_SUPPRESS_LOG_CALLBACK_WARN: setting },
		);
		expect(run.exitCode).toBe(0);
		expect(run.result).toBe(2);
		expect(run.stderr.trim()).toBe(
			setting === "1"
				? ""
				: "[webtransport] log callback failed: typed\n[webtransport] log callback failed: plain",
		);
	}
});
