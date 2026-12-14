import { expect, test } from "bun:test";
import { childResult, runChild } from "../helpers/child.js";

// Isolate the filesystem fault hooks and deterministic temporary names.
test("file ticket cleanup closes descriptors and removes only owned temporary files", async () => {
	const store = new URL(
		"../../src/wasm/client/ticket-store-hosts.ts",
		import.meta.url,
	).href;
	const result = childResult(
		await runChild(
			`
const STORE=${JSON.stringify(store)};
import fs from "node:fs";
import { mock } from "bun:test";
import { join } from "node:path";
const dir = join(import.meta.dir, "tickets");
const real = { ...fs };
const fault = new Error("injected ticket failure");
let fd;
let privateAtCreate = false;
let mode = "";
mock.module("node:fs", () => ({
	...real,
	openSync(...args) {
		const result = real.openSync(...args);
		if (String(args[0]).startsWith(dir)) {
            fd = result;
            if (args[1] === "wx" && !mode) {
                privateAtCreate = process.platform === "win32" || args[2] === 0o600;
                // Exercise tightening even when the process mask removes owner access.
                if (process.platform !== "win32") real.fchmodSync(fd, 0o400);
            }
        }
		return result;
	},
	writeFileSync(...args) {
		if (mode === "write" && args[0] === fd) throw fault;
		return real.writeFileSync(...args);
	},
	renameSync(...args) {
		if (mode === "rename") throw fault;
		return real.renameSync(...args);
	},
}));
const { FileTicketStoreHost } = await import(STORE);
real.mkdirSync(dir, { mode: 0o755 });
if (process.platform !== "win32") real.chmodSync(dir, 0o755);
const store = new FileTicketStoreHost(dir);
const key = "fixture";
const dest = join(dir, Buffer.from(key).toString("base64url") + ".ticket");
Date.now = () => 123;
Math.random = () => 0.5;
const tmp = dest + "." + process.pid + ".123.i.tmp";
const closed = () => {
	try {
		real.fstatSync(fd);
		return false;
	} catch (e) {
		return e.code === "EBADF";
	}
};
await store.put(key, Uint8Array.of(7, 8));
const successClosed = closed();
const permissions = privateAtCreate && (
	process.platform === "win32" ||
	((real.statSync(dest).mode & 0o777) === 0o600 &&
		(real.statSync(dir).mode & 0o777) === 0o700));
fd = undefined;
const read = [...(await store.get(key))];
const readClosed = process.platform === "win32" ? fd === undefined : closed();
real.writeFileSync(tmp, Uint8Array.of(3, 4));
let collision;
try {
	await store.put(key, Uint8Array.of(5));
} catch (e) {
	collision = e.code;
}
const preserved = real.existsSync(tmp) ? [...real.readFileSync(tmp)] : null;
const original = [...real.readFileSync(dest)];
if (real.existsSync(tmp)) real.unlinkSync(tmp);
const failures = [];
for (mode of ["write", "rename"]) {
	fd = undefined;
	let same = false;
	try {
		await store.put(key, Uint8Array.of(9));
	} catch (e) {
		same = e === fault;
	}
	failures.push({
		same,
		closed: closed(),
		removed: !real.existsSync(tmp),
		bytes: [...real.readFileSync(dest)],
	});
}
report({
	collision,
	preserved,
	original,
	successClosed,
	permissions,
	read,
	readClosed,
	failures,
});
`,
			{},
			15000,
		),
	);
	const failure = { same: true, closed: true, removed: true, bytes: [7, 8] };
	expect(result).toEqual({
		collision: "EEXIST",
		preserved: [3, 4],
		original: [7, 8],
		successClosed: true,
		permissions: true,
		read: [7, 8],
		readClosed: true,
		failures: [failure, failure],
	});
}, 20000);
