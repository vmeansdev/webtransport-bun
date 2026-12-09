export const DEFAULT_MAX_LINES = 300;

export const SOURCE_ROOTS = [
	{ dir: "packages/webtransport/src", ext: ".ts" },
	{ dir: "crates/native/src", ext: ".rs" },
	{ dir: "crates/wasm/src", ext: ".rs" },
	{ dir: "scripts", ext: ".ts" },
	{ dir: "crates/reference/src", ext: ".rs" },
	{ dir: "crates/adversary/src", ext: ".rs" },
] as const;

export const FLOORED_NATIVE_LOGIC_FILES = new Set([
	"crates/native/src/limits.rs",
	"crates/native/src/server.rs",
	"crates/native/src/server/drain.rs",
	"crates/native/src/server/tls_rotation.rs",
	"crates/native/src/session.rs",
	"crates/native/src/session/datagrams_recv.rs",
	"crates/native/src/session/datagrams_send.rs",
	"crates/native/src/session/stream_discard.rs",
	"crates/native/src/session/streams.rs",
	"crates/native/src/spawn_tracked.rs",
]);

export const ALLOWED_INDEX_VALUE_IMPORTERS = new Set([
	"packages/webtransport/src/internal.ts",
	"packages/webtransport/src/portable/portable-native.ts",
]);

// Engine of a packages/webtransport/src module, by path relative to src: the
// native/ and wasm/ trees, plus the few engine files that live elsewhere.
export const WASM_TS_DIR = "wasm/";
export const NATIVE_TS_DIR = "native/";
export const WASM_TS_FILES = new Set(["wasm.ts", "sink/wasm-sink.ts"]);
export const NATIVE_TS_FILES = new Set([
	"index.ts",
	"portable/portable-native.ts",
]);
// Imported by both engines, so it imports neither.
export const NEUTRAL_TS_DIR = "shared/";
