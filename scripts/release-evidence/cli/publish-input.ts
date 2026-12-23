import { createHash } from "node:crypto";
import {
	closeSync,
	openSync,
	readdirSync,
	readFileSync,
	readSync,
} from "node:fs";
import { join } from "node:path";
import { isObject } from "../lib/manifest-shape.ts";

// The published evidence carries only the identity. Check the original
// download before --select discards the tarball, as publish.yml does.
export function checkPublishInput(dir: string): void {
	const files = readdirSync(dir, { withFileTypes: true });
	const tarball = files.find((file) => file.name.endsWith(".tgz"));
	if (
		files.length !== 2 ||
		!files.every((file) => file.isFile()) ||
		!tarball ||
		!files.some((file) => file.name === "candidate-identity.json")
	)
		throw new Error(
			"npm-publish-input requires exactly one tarball and candidate-identity.json",
		);
	const identity: unknown = JSON.parse(
		readFileSync(join(dir, "candidate-identity.json"), "utf8"),
	);
	if (!isObject(identity) || identity.tarball !== tarball.name)
		throw new Error("npm-publish-input tarball name mismatch");
	const digest = createHash("sha256");
	const fd = openSync(join(dir, tarball.name), "r");
	try {
		const chunk = Buffer.alloc(64 * 1024);
		for (;;) {
			const n = readSync(fd, chunk);
			if (n === 0) break;
			digest.update(chunk.subarray(0, n));
		}
	} finally {
		closeSync(fd);
	}
	if (digest.digest("hex") !== identity.tarballSha256)
		throw new Error("npm-publish-input tarball digest mismatch");
}
