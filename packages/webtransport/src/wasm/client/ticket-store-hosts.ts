import {
	chmodSync,
	closeSync,
	constants,
	fchmodSync,
	fstatSync,
	lstatSync,
	mkdirSync,
	openSync,
	readFileSync,
	renameSync,
	unlinkSync,
	writeFileSync,
} from "node:fs";
import { join } from "node:path";
import type { TicketStoreHost } from "../endpoint/endpoint.js";

const POSIX_TICKET_DIRECTORY_MODE = 0o700;
const POSIX_TICKET_FILE_MODE = 0o600;

function isErrno(error: unknown, code: string): boolean {
	return (
		typeof error === "object" &&
		error !== null &&
		"code" in error &&
		(error as { code?: unknown }).code === code
	);
}

/** Best-effort cleanup: a failure here must never replace the operation's own outcome. */
function quietly(cleanup: () => void): void {
	try {
		cleanup();
	} catch {
		// Intentionally ignored.
	}
}

function rejectUnsafeTicketPath(path: string): void {
	const stat = lstatSync(path);
	if (stat.isSymbolicLink()) {
		throw new Error(`Refusing symlink ticket path: ${path}`);
	}
	if (!stat.isFile()) {
		throw new Error(`Refusing non-regular ticket path: ${path}`);
	}
}

function readTicket(path: string): Uint8Array | null {
	try {
		rejectUnsafeTicketPath(path);
	} catch (error) {
		if (isErrno(error, "ENOENT")) return null;
		throw error;
	}

	if (process.platform === "win32") {
		return new Uint8Array(readFileSync(path));
	}

	let fd: number | undefined;
	try {
		fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW);
		const stat = fstatSync(fd);
		if (!stat.isFile()) {
			throw new Error(`Refusing non-regular ticket path: ${path}`);
		}
		const ticket = new Uint8Array(readFileSync(fd));
		fchmodSync(fd, POSIX_TICKET_FILE_MODE);
		return ticket;
	} catch (error) {
		if (isErrno(error, "ENOENT")) return null;
		if (isErrno(error, "ELOOP")) {
			throw new Error(`Refusing symlink ticket path: ${path}`, {
				cause: error,
			});
		}
		throw error;
	} finally {
		if (fd !== undefined) {
			const open = fd;
			quietly(() => closeSync(open));
		}
	}
}

function keyToFile(dir: string, key: string): string {
	const safe = Buffer.from(key, "utf8").toString("base64url");
	return join(dir, `${safe}.ticket`);
}

/** Bun/Node durable TicketStoreHost using one file per authority key. */
export class FileTicketStoreHost implements TicketStoreHost {
	constructor(private readonly directory: string) {
		mkdirSync(directory, {
			recursive: true,
			mode: POSIX_TICKET_DIRECTORY_MODE,
		});
		const stat = lstatSync(directory);
		if (stat.isSymbolicLink() || !stat.isDirectory()) {
			throw new Error(`Refusing unsafe ticket directory: ${directory}`);
		}
		if (process.platform !== "win32") {
			chmodSync(directory, POSIX_TICKET_DIRECTORY_MODE);
		}
	}

	async get(key: string): Promise<Uint8Array | null> {
		return readTicket(keyToFile(this.directory, key));
	}

	async put(key: string, ticket: Uint8Array): Promise<void> {
		const path = keyToFile(this.directory, key);
		try {
			rejectUnsafeTicketPath(path);
		} catch (error) {
			if (!isErrno(error, "ENOENT")) throw error;
		}

		const tmp = `${path}.${process.pid}.${Date.now()}.${Math.random()
			.toString(36)
			.slice(2)}.tmp`;
		// A failed exclusive create grants no ownership of the existing path.
		// String flags, not numeric constants: Bun 1.3.9 on Windows fails an
		// openSync with numeric O_CREAT|O_EXCL|O_WRONLY flags with a spurious
		// ENOENT (1.3.14 is fine); "wx" is the same create-exclusive-write
		// contract on every platform. Mode is meaningless on Windows (the
		// POSIX tightening below is already skipped there).
		let fd: number | undefined =
			process.platform === "win32"
				? openSync(tmp, "wx")
				: openSync(tmp, "wx", POSIX_TICKET_FILE_MODE);
		let renamed = false;
		try {
			writeFileSync(fd, ticket);
			if (process.platform !== "win32") {
				fchmodSync(fd, POSIX_TICKET_FILE_MODE);
			}
			closeSync(fd);
			fd = undefined;
			renameSync(tmp, path);
			renamed = true;
		} finally {
			if (fd !== undefined) {
				const open = fd;
				quietly(() => closeSync(open));
			}
			if (!renamed) quietly(() => unlinkSync(tmp));
		}
	}

	async take(key: string): Promise<Uint8Array | null> {
		const path = keyToFile(this.directory, key);
		// Claim the ticket with an atomic rename before reading it. A plain
		// read-then-unlink lets two processes sharing this directory both read
		// the ticket before either unlinks it and replay the same 0-RTT ticket;
		// rename has exactly one winner (the same single-use guarantee the
		// IndexedDB host gets from its single readwrite transaction).
		const claim = `${path}.take-${process.pid}-${takeSequence++}`;
		try {
			renameSync(path, claim);
		} catch (error) {
			if (isErrno(error, "ENOENT")) return null;
			throw error;
		}
		try {
			return readTicket(claim);
		} finally {
			quietly(() => unlinkSync(claim));
		}
	}
}

/** Monotonic suffix so concurrent take() claims in one process never collide. */
let takeSequence = 0;

export { IndexedDBTicketStoreHost } from "./ticket-store-idb.js";
