import { expect, it } from "bun:test";
import { execFileSync } from "node:child_process";
import { createECDH } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	__TESTING__,
	ensureInteropCerts,
	resolveOpenSSLExecutable,
	resolvePublishedMaterialPaths,
} from "../../../../../tools/interop/prepare-certs.ts";
import { createServer } from "../../../src/index.js";

// Encode a non-secret fixture with a leading zero both ways. Only the
// length fields and that leading byte differ. The public point stays fixed.
function fixture(short: boolean) {
	const scalar = Buffer.alloc(32, 1);
	scalar[0] = 0;
	const ec = createECDH("prime256v1");
	ec.setPrivateKey(scalar);
	const header = Buffer.from(
		"308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b0201010420",
		"hex",
	);
	if (short)
		for (const offset of [2, 28, 30, 35])
			header[offset] = (header[offset] ?? 0) - 1;
	const der = Buffer.concat([
		header,
		scalar.subarray(short ? 1 : 0),
		Buffer.from("a144034200", "hex"),
		ec.getPublicKey(),
	]);
	return [
		"-----BEGIN PRIVATE KEY-----",
		...(der.toString("base64").match(/.{1,64}/g) ?? []),
		"-----END PRIVATE KEY-----",
		"",
	].join("\n");
}

it("replaces a shortened interop scalar that fails native startup and reuses the verified replacement", async () => {
	const dir = mkdtempSync(join(tmpdir(), "interop-identity-"));
	const previous = process.env.WEBTRANSPORT_INTEROP_CERT_DIR;
	process.env.WEBTRANSPORT_INTEROP_CERT_DIR = dir;
	try {
		const key = join(dir, "key.pem"),
			cert = join(dir, "cert.pem");
		writeFileSync(key, fixture(false), { mode: 0o600 });
		execFileSync(
			resolveOpenSSLExecutable(),
			[
				"req",
				"-new",
				"-x509",
				"-key",
				key,
				"-out",
				cert,
				"-days",
				"10",
				"-subj",
				"/CN=localhost",
				"-addext",
				"subjectAltName = DNS:localhost,IP:127.0.0.1",
			],
			{ timeout: 10000 },
		);
		const start = (certPem: string, keyPem: string) =>
			createServer({
				host: "127.0.0.1",
				port: 0,
				tls: { certPem, keyPem },
				onSession() {},
			});
		const certPem = readFileSync(cert, "utf8");
		expect(__TESTING__.hasValidMaterial(dir)).toBe(true);
		const server = start(certPem, fixture(false));
		try {
			expect(server.address.port).toBeGreaterThan(0);
		} finally {
			await server.close();
		}
		writeFileSync(key, fixture(true));
		expect(() => start(certPem, fixture(true))).toThrow(
			/E_TLS.*failed to build certified key/,
		);
		expect(__TESTING__.hasValidMaterial(dir)).toBe(false);
		await ensureInteropCerts();
		const fresh = resolvePublishedMaterialPaths(dir);
		expect(fresh.certDir).not.toBe(dir);
		expect(__TESTING__.hasValidMaterial(dir)).toBe(true);
		const replacement = start(
			readFileSync(fresh.certPath, "utf8"),
			readFileSync(fresh.keyPath, "utf8"),
		);
		try {
			expect(replacement.address.port).toBeGreaterThan(0);
		} finally {
			await replacement.close();
		}
		await ensureInteropCerts();
		expect(resolvePublishedMaterialPaths(dir)).toEqual(fresh);
	} finally {
		if (previous === undefined)
			delete process.env.WEBTRANSPORT_INTEROP_CERT_DIR;
		else process.env.WEBTRANSPORT_INTEROP_CERT_DIR = previous;
		rmSync(dir, { recursive: true, force: true });
	}
}, 30000);
