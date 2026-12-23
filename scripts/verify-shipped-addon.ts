import { createHash } from "node:crypto";
import { lstatSync, readFileSync } from "node:fs";
import { join } from "node:path";

// A platform artifact may include other prebuilds. Verify the exact one
// exported to WEBTRANSPORT_NATIVE_ADDON_PATH, once, before any probe.
const [directory, name] = process.argv.slice(2);
if (
	!directory ||
	!name ||
	!/^webtransport-native\.[a-z0-9-]+\.node$/.test(name)
) {
	throw new Error("expected a prebuild directory and an addon basename");
}
const addon = join(directory, name);
if (!lstatSync(addon).isFile())
	throw new Error("expected a regular addon file");
const manifest = readFileSync(join(directory, "SHA256SUMS"), "utf8");
const entries = new Map<string, string>();
for (const line of manifest.replace(/\r?\n$/, "").split(/\r?\n/)) {
	const match = /^([0-9a-f]{64}) {2}([a-zA-Z0-9._-]+\.node)$/.exec(line);
	if (!match?.[1] || !match[2]) throw new Error("invalid addon checksum entry");
	if (entries.has(match[2])) throw new Error("duplicate addon checksum entry");
	entries.set(match[2], match[1]);
}
const expected = entries.get(name);
if (!expected) throw new Error("missing exact addon checksum entry");
const actual = createHash("sha256").update(readFileSync(addon)).digest("hex");
if (actual !== expected) throw new Error("shipped addon digest mismatch");
