import { describe, expect, it } from "bun:test";
import { createSocket } from "node:dgram";
import { readFileSync } from "node:fs";
import { isBuiltin } from "node:module";
import { isIP } from "node:net";
import { networkInterfaces } from "node:os";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import {
	connect,
	createServer,
	E_INVALID_ARGUMENT,
	WebTransportError,
} from "../../../src/index.js";
import { normalizeBindHost } from "../../../src/shared/bind-host.js";
import { withTimeout } from "../../helpers/harness.js";

const CONNECT_OPTS = {
	tls: { insecureSkipVerify: true, serverName: "bind-host.test" },
	limits: { handshakeTimeoutMs: 3000 },
};

async function hasIpv6Loopback(): Promise<boolean> {
	const socket = createSocket("udp6");
	try {
		return await new Promise<boolean>((resolve) => {
			socket.once("error", () => resolve(false));
			socket.bind(0, "::1", () => resolve(true));
		});
	} finally {
		socket.close();
	}
}

const ipv6 = await hasIpv6Loopback();

async function reaches(url: string): Promise<boolean> {
	try {
		const session = await connect(url, CONNECT_OPTS);
		session.close();
		await session.closed;
		return true;
	} catch {
		return false;
	}
}

describe("normalizeBindHost", () => {
	it("accepts IP literals and strips IPv6 brackets", () => {
		expect(normalizeBindHost("0.0.0.0")).toEqual({ host: "0.0.0.0" });
		expect(normalizeBindHost("127.0.0.1")).toEqual({ host: "127.0.0.1" });
		expect(normalizeBindHost("::")).toEqual({ host: "::" });
		expect(normalizeBindHost("[::1]")).toEqual({ host: "::1" });
	});

	it("rejects hostnames, malformed literals and non-strings", () => {
		for (const bad of ["localhost", "example.com", "", "[::1", "1.2.3.4:5"]) {
			expect("error" in normalizeBindHost(bad)).toBe(true);
		}
		expect("error" in normalizeBindHost(4433)).toBe(true);
	});
});

describe("normalizeBindHost is web-safe and matches the native bind parser", () => {
	it("imports no node: builtin, so the wasm createServer can use it in an IWA", () => {
		const source = readFileSync(
			fileURLToPath(
				new URL("../../../src/shared/bind-host.ts", import.meta.url),
			),
			"utf8",
		);
		const imports = ts.preProcessFile(source, true, true).importedFiles;
		expect(
			imports
				.map(({ fileName }) => fileName)
				.filter((name) => name.startsWith("node:") || isBuiltin(name)),
		).toEqual([]);
	});

	it("agrees with node:net isIP on every literal the native bind can parse", () => {
		const corpus = [
			"0.0.0.0",
			"255.255.255.255",
			"256.1.1.1",
			"01.2.3.4",
			"1.2.3",
			"1.2.3.4.5",
			" 1.2.3.4",
			"::",
			"::1",
			"::ffff:1.2.3.4",
			"::1.2.3.4",
			"1:2:3:4:5:6:7:8",
			"1:2:3:4:5:6:7:8:9",
			"1::2::3",
			"FE80::ABCD",
			"fe80:0000:0000:0000:0000:0000:0000:0001",
			"00001::",
			"g::1",
			":::",
			"1:2:3:4:5:6:1.2.3.4",
		];
		for (const literal of corpus) {
			expect([literal, "error" in normalizeBindHost(literal)]).toEqual([
				literal,
				isIP(literal) === 0,
			]);
		}
	});

	it("refuses an IPv6 zone id, which the native bind parser cannot take", () => {
		expect(normalizeBindHost("fe80::1%en0")).toEqual({
			error: expect.stringContaining('got "fe80::1%en0"'),
		});
	});
});

describe("createServer host", () => {
	it("throws E_INVALID_ARGUMENT for a hostname instead of binding every interface", () => {
		let caught: unknown;
		try {
			createServer({
				host: "localhost",
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: () => {},
			});
		} catch (err) {
			caught = err;
		}
		expect(caught).toBeInstanceOf(WebTransportError);
		expect((caught as WebTransportError).code).toBe(E_INVALID_ARGUMENT);
		expect((caught as Error).message).toContain('"localhost"');
	});

	it("accepts a connection on the selected loopback address", async () => {
		const server = createServer({
			host: "127.0.0.1",
			port: 0,
			tls: { certPem: "", keyPem: "" },
			onSession: () => {},
		});
		try {
			const { port } = server.address;
			expect(port).toBeGreaterThan(0);
			expect(server.address.host).toBe("127.0.0.1");
			expect(await reaches(`https://127.0.0.1:${port}`)).toBe(true);
		} finally {
			await server.close();
		}
	});

	// server.address echoes the requested host. Reserve the same port on
	// another local address to catch a socket actually bound to 0.0.0.0.
	const otherAddress = Object.values(networkInterfaces())
		.flat()
		.find((entry) => entry?.family === "IPv4" && !entry.internal)?.address;
	it.skipIf(!otherAddress)(
		"leaves the selected port free on another interface",
		async () => {
			const server = createServer({
				host: "127.0.0.1",
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: () => {},
			});
			const probe = createSocket("udp4");
			try {
				const { port } = server.address;
				await withTimeout(
					new Promise<void>((resolve, reject) => {
						probe.once("error", reject);
						probe.bind(port, otherAddress, resolve);
					}),
					2000,
					"bind on a second interface",
				);
				expect(probe.address()).toMatchObject({ address: otherAddress, port });
			} finally {
				probe.close();
				await server.close();
			}
		},
	);

	it.skipIf(!ipv6)(
		'"::" accepts IPv4 and IPv6 clients, so localhost works whichever family resolves first',
		async () => {
			const server = createServer({
				host: "[::]",
				port: 0,
				tls: { certPem: "", keyPem: "" },
				onSession: () => {},
			});
			try {
				const { port } = server.address;
				expect(port).toBeGreaterThan(0);
				expect(server.address.host).toBe("::");
				expect(await reaches(`https://127.0.0.1:${port}`)).toBe(true);
				expect(await reaches(`https://[::1]:${port}`)).toBe(true);
				expect(await reaches(`https://localhost:${port}`)).toBe(true);
			} finally {
				await server.close();
			}
		},
	);
});
