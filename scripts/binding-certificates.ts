/** Certificates the tests of bindings/ use, made anew for each run. */
import { randomInt } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { run } from "./c-library.ts";

/**
 * An authority, `ca.pem`, and a certificate of its for 127.0.0.1, `leaf.pem`
 * with `leaf.key`: what iOS takes for a proper chain, and short-lived enough
 * to be pinned.
 */
export function bindingCertificates(directory: string): void {
	rmSync(directory, { recursive: true, force: true });
	mkdirSync(directory, { recursive: true });
	const at = (name: string) => join(directory, name);
	// In steps that OpenSSL 1.1 and LibreSSL know too.
	const made = (name: string, extensions: string[], signer: string[]) => {
		const [key, asked] = [at(`${name}.key`), at(`${name}.csr`)];
		const [extra, serial] = [at(`${name}.ext`), `0x${randomInt(2 ** 40)}`];
		const curve = ["-name", "prime256v1", "-genkey", "-noout"];
		run(["openssl", "ecparam", ...curve, "-out", key]);
		const subject = ["-subj", `/CN=Test ${name}`];
		run(["openssl", "req", "-new", "-key", key, ...subject, "-out", asked]);
		writeFileSync(extra, extensions.join("\n"));
		run([
			...["openssl", "x509", "-req", "-sha256", "-days", "10", "-in", asked],
			...["-extfile", extra, "-set_serial", serial, ...signer],
			...["-out", at(`${name}.pem`)],
		]);
		rmSync(asked);
		rmSync(extra);
	};
	made(
		"ca",
		["basicConstraints=critical,CA:TRUE", "keyUsage=critical,keyCertSign"],
		["-signkey", at("ca.key")],
	);
	made(
		"leaf",
		[
			"subjectAltName=IP:127.0.0.1,DNS:localhost",
			"basicConstraints=critical,CA:FALSE",
			"keyUsage=critical,digitalSignature",
			"extendedKeyUsage=serverAuth",
		],
		["-CA", at("ca.pem"), "-CAkey", at("ca.key")],
	);
	rmSync(at("ca.key"));
	if (!readFileSync(at("leaf.pem"), "utf8").includes("BEGIN CERTIFICATE")) {
		throw new Error("openssl made no certificate");
	}
	writeFileSync(at(".gitignore"), "*\n");
}
