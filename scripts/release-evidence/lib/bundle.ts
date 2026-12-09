import { createHash } from "node:crypto";
import { gunzipSync, gzipSync, inflateRawSync } from "node:zlib";

// ---------------------------------------------------------------------------
// Hashing and deterministic bundles

export function sha256Hex(data: Uint8Array): string {
	return createHash("sha256").update(data).digest("hex");
}

export function isSafeMemberName(name: string): boolean {
	if (name.length === 0 || name.length > 255) return false;
	if (name.startsWith("/") || name.includes("\\") || name.includes("\0"))
		return false;
	return name
		.split("/")
		.every((part) => part.length > 0 && part !== "." && part !== "..");
}

export type BundleMember = { name: string; data: Uint8Array };

function writeOctal(
	header: Uint8Array,
	offset: number,
	length: number,
	value: number,
) {
	const text = value.toString(8).padStart(length - 1, "0");
	header.set(new TextEncoder().encode(text), offset);
	header[offset + length - 1] = 0;
}

function writeText(
	header: Uint8Array,
	offset: number,
	length: number,
	text: string,
) {
	const bytes = new TextEncoder().encode(text);
	if (bytes.length > length)
		throw new Error(`tar header field too long: ${text}`);
	header.set(bytes, offset);
}

/** Minimal deterministic ustar writer: sorted members, fixed mode/owner/mtime,
 * terminated by exactly two zero blocks. */
export function createTar(members: BundleMember[]): Uint8Array {
	const sorted = [...members].sort((a, b) =>
		a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
	);
	const blocks: Uint8Array[] = [];
	for (const member of sorted) {
		if (!isSafeMemberName(member.name))
			throw new Error(`unsafe bundle member name: ${member.name}`);
		const header = new Uint8Array(512);
		let name = member.name;
		let prefix = "";
		if (new TextEncoder().encode(name).length > 100) {
			const split = name.lastIndexOf("/", name.length - 1);
			const candidatePrefix = split > 0 ? name.slice(0, split) : "";
			const candidateName = split > 0 ? name.slice(split + 1) : name;
			if (
				candidatePrefix.length > 155 ||
				candidateName.length > 100 ||
				split <= 0
			)
				throw new Error(`bundle member name too long: ${member.name}`);
			prefix = candidatePrefix;
			name = candidateName;
		}
		writeText(header, 0, 100, name);
		writeOctal(header, 100, 8, 0o644);
		writeOctal(header, 108, 8, 0);
		writeOctal(header, 116, 8, 0);
		writeOctal(header, 124, 12, member.data.length);
		writeOctal(header, 136, 12, 0);
		header.fill(0x20, 148, 156);
		header[156] = 0x30; // '0' regular file
		writeText(header, 257, 6, "ustar");
		writeText(header, 263, 2, "00");
		writeText(header, 345, 155, prefix);
		let checksum = 0;
		for (const byte of header) checksum += byte;
		const checksumText = `${checksum.toString(8).padStart(6, "0")}\0 `;
		writeText(header, 148, 8, checksumText);
		blocks.push(header);
		blocks.push(member.data);
		const padding = (512 - (member.data.length % 512)) % 512;
		if (padding > 0) blocks.push(new Uint8Array(padding));
	}
	blocks.push(new Uint8Array(1024));
	const total = blocks.reduce((sum, block) => sum + block.length, 0);
	const tar = new Uint8Array(total);
	let offset = 0;
	for (const block of blocks) {
		tar.set(block, offset);
		offset += block.length;
	}
	return tar;
}

export function createTarGz(members: BundleMember[]): Uint8Array {
	return new Uint8Array(gzipSync(createTar(members), { level: 9 }));
}

function readCString(
	bytes: Uint8Array,
	offset: number,
	length: number,
): string {
	const slice = bytes.subarray(offset, offset + length);
	const end = slice.indexOf(0);
	return new TextDecoder().decode(end === -1 ? slice : slice.subarray(0, end));
}

function equalBytes(a: Uint8Array, b: Uint8Array): boolean {
	if (a.length !== b.length) return false;
	for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) return false;
	return true;
}

/**
 * Inflate a bundle, refusing anything a scan could miss: the gzip stream must
 * be a single member with no header extras (FNAME/FEXTRA/FCOMMENT) and no
 * bytes after its trailer.
 */
function inflateSingleGzipMember(data: Uint8Array): Uint8Array {
	if (
		data.length < 18 ||
		data[0] !== 0x1f ||
		data[1] !== 0x8b ||
		data[2] !== 0x08
	)
		throw new Error("bundle is not a gzip stream");
	if (data[3] !== 0) throw new Error("bundle gzip header carries extra fields");
	const raw = inflateRawSync(data.subarray(10), { info: true }) as unknown as {
		buffer: Uint8Array;
		engine: { bytesWritten: number };
	};
	const consumed = raw.engine.bytesWritten;
	if (10 + consumed + 8 !== data.length)
		throw new Error("bundle has bytes after its gzip stream");
	const inflated = new Uint8Array(gunzipSync(data));
	if (!equalBytes(inflated, new Uint8Array(raw.buffer)))
		throw new Error("bundle gzip stream is not a single member");
	return inflated;
}

/**
 * Reads only what `createTarGz` writes: regular files with safe names, in
 * order, followed by exactly the end-of-archive marker. Every decompressed
 * byte is accounted for: the archive must be byte-identical to the canonical
 * archive of the members it lists, so nothing can hide in padding, header
 * fields, after the end-of-archive marker, or in unlisted members.
 */
export function readTarGz(data: Uint8Array): BundleMember[] {
	const tar = inflateSingleGzipMember(data);
	const members: BundleMember[] = [];
	let offset = 0;
	let terminated = false;
	while (offset + 512 <= tar.length) {
		const header = tar.subarray(offset, offset + 512);
		if (header.every((byte) => byte === 0)) {
			terminated = true;
			break;
		}
		const name = readCString(header, 0, 100);
		const prefix = readCString(header, 345, 155);
		const fullName = prefix ? `${prefix}/${name}` : name;
		const type = header[156];
		if (type !== 0x30)
			throw new Error("bundle contains a member that is not a regular file");
		if (!isSafeMemberName(fullName))
			throw new Error("bundle contains an unsafe member name");
		const sizeText = readCString(header, 124, 12);
		if (!/^[0-7]{1,11}$/.test(sizeText))
			throw new Error("bundle member has an invalid size");
		const size = Number.parseInt(sizeText, 8);
		const start = offset + 512;
		if (start + size > tar.length)
			throw new Error("bundle member is truncated");
		members.push({ name: fullName, data: tar.slice(start, start + size) });
		offset = start + Math.ceil(size / 512) * 512;
	}
	if (!terminated) throw new Error("bundle has no end-of-archive marker");
	if (!equalBytes(tar, createTar(members)))
		throw new Error(
			"bundle is not canonical: it carries bytes outside its listed members",
		);
	return members;
}
