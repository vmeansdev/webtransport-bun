import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { breaks, parse } from "../../../../scripts/check-c-abi.ts";

const ROOT = resolve(import.meta.dir, "../../../..");
const header = readFileSync(
	join(ROOT, "crates/ffi/include/webtransport.h"),
	"utf8",
);

/** What changing the header like this breaks. */
function changed(from: string | RegExp, to: string): string[] {
	const after = header.replace(from, to);
	expect(after).not.toBe(header);
	return breaks(parse(header), parse(after));
}

describe("the C ABI check", () => {
	test("sees everything the header declares", () => {
		const abi = parse(header);
		const count = (pattern: RegExp) => [...header.matchAll(pattern)].length;
		expect(abi.functions.size).toBe(count(/^WT_API /gm));
		expect(abi.structs.size).toBe(count(/^typedef struct \w+ \{/gm));
		expect(abi.types.size).toBe(count(/^typedef (?!struct \w+ \{)/gm));
		expect(abi.constants.size).toBe(count(/^#define WT_\w+ [\dU(]/gm));
		expect(abi.constants.size).toBeGreaterThan(40);
		expect(breaks(abi, abi)).toEqual([]);
	});

	test("allows what old programs do not notice", () => {
		expect(
			changed("WT_API", "WT_API wt_status wt_new(\n    int32_t a);\n\nWT_API"),
		).toEqual([]);
		expect(
			changed(/^#define WT_OK/m, "#define WT_E_NEW 99\n#define WT_OK"),
		).toEqual([]);
		expect(changed("} wt_limits;", "    uint64_t more;\n} wt_limits;")).toEqual(
			[],
		);
		expect(
			changed("} wt_completion;", "    uint64_t more;\n} wt_completion;"),
		).toEqual([]);
		expect(
			changed("} wt_server_stats;", "    uint64_t x;\n} wt_server_stats;"),
		).toEqual([]);
	});

	test("refuses what they do", () => {
		const one = (found: string[], name: string) => {
			expect(found).toHaveLength(1);
			expect(found[0]).toStartWith(name);
		};
		one(changed("#define WT_E_TLS 3", "#define WT_E_TLS 4"), "WT_E_TLS");
		one(
			changed("uint32_t wt_server_port(", "uint16_t wt_server_port("),
			"wt_server_port",
		);
		one(changed("wt_server_port(", "wt_server_get_port("), "wt_server_port");
		one(changed("} wt_error;", "    uint64_t more;\n} wt_error;"), "wt_error");
		one(changed("} wt_str;", "    uint64_t more;\n} wt_str;"), "wt_str");
		one(
			changed(
				"    uint32_t struct_size;\n",
				"    uint32_t struct_size;\n    uint32_t more;\n",
			),
			"wt_",
		);
		one(changed("typedef uint64_t wt_cq;", "typedef uint32_t wt_cq;"), "wt_cq");
	});
});
