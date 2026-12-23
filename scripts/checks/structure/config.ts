export const DEFAULT_MAX_LINES = 300;

export const SOURCE_ROOTS = [
	{ dir: "packages/webtransport/src", ext: ".ts" },
	{ dir: "crates/core/src", ext: ".rs" },
	{ dir: "crates/ffi/src", ext: ".rs" },
	{ dir: "crates/native/src", ext: ".rs" },
	{ dir: "crates/wasm/src", ext: ".rs" },
	{ dir: "scripts", ext: ".ts" },
	{ dir: "crates/reference/src", ext: ".rs" },
	{ dir: "crates/adversary/src", ext: ".rs" },
] as const;

export const FLOORED_NATIVE_LOGIC_FILES = new Set([
	"crates/core/src/limits.rs",
	"crates/core/src/server.rs",
	"crates/core/src/server/drain.rs",
	"crates/core/src/server/tls_rotation.rs",
	"crates/core/src/session.rs",
	"crates/core/src/session/datagrams_recv.rs",
	"crates/core/src/session/datagrams_send.rs",
	"crates/core/src/session/stream_discard.rs",
	"crates/core/src/session/streams.rs",
	"crates/core/src/spawn_tracked.rs",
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
