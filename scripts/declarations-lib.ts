import { dirname, relative, resolve } from "node:path";
import ts from "typescript";

/**
 * Emit the `.d.ts` files a tsconfig would produce, in memory, keyed by their
 * path relative to the config's `outDir` with `/` separators and LF line
 * endings, so the result is the same on every OS and needs no prior build.
 */
export function emitDeclarations(tsconfigPath: string): Map<string, string> {
	const configPath = resolve(tsconfigPath);
	const read = ts.readConfigFile(configPath, ts.sys.readFile);
	if (read.error) throw new Error(formatDiagnostics([read.error]));
	const parsed = ts.parseJsonConfigFileContent(
		read.config,
		ts.sys,
		dirname(configPath),
		{
			noEmit: false,
			declaration: true,
			emitDeclarationOnly: true,
			declarationMap: false,
			sourceMap: false,
		},
		configPath,
	);
	if (parsed.errors.length > 0)
		throw new Error(formatDiagnostics(parsed.errors));
	const outDir = parsed.options.outDir;
	if (!outDir) throw new Error(`${tsconfigPath} has no outDir`);
	const program = ts.createProgram(parsed.fileNames, parsed.options);
	const files = new Map<string, string>();
	const result = program.emit(
		undefined,
		(fileName, text) => {
			if (!fileName.endsWith(".d.ts")) return;
			const key = relative(outDir, fileName).split("\\").join("/");
			files.set(key, text.replace(/\r\n?/g, "\n"));
		},
		undefined,
		true,
	);
	const diagnostics = [
		...ts.getPreEmitDiagnostics(program),
		...result.diagnostics,
	];
	if (diagnostics.length > 0) throw new Error(formatDiagnostics(diagnostics));
	return files;
}

function formatDiagnostics(diagnostics: readonly ts.Diagnostic[]): string {
	return ts.formatDiagnostics(diagnostics, {
		getCanonicalFileName: (name) => name,
		getCurrentDirectory: () => process.cwd(),
		getNewLine: () => "\n",
	});
}

export type ExperimentalTag = {
	file: string;
	/** Enclosing class, interface or object type, when the tag is on a member. */
	owner?: string;
	name: string;
};

const TOP_LEVEL =
	/^(?:export\s+)?(?:declare\s+)?(?:abstract\s+)?(?:function|class|interface|type|const|let|var|enum|namespace)\s+([A-Za-z_$][\w$]*)/;
const MEMBER =
	/^\s*(?:(?:readonly|static|get|set|public|abstract)\s+)*([A-Za-z_$][\w$]*)\??\s*[:(<]/;
const OWNER =
	/^(?:export\s+)?(?:declare\s+)?(?:abstract\s+)?(?:class|interface)\s+([A-Za-z_$][\w$]*)|^(?:export\s+)?(?:declare\s+)?type\s+([A-Za-z_$][\w$]*)\b.*\{\s*$/;

/** Every declaration in `files` whose TSDoc carries `@experimental`. */
export function experimentalTags(
	files: ReadonlyMap<string, string>,
): ExperimentalTag[] {
	const tags: ExperimentalTag[] = [];
	for (const [file, text] of [...files].sort(([a], [b]) =>
		a < b ? -1 : a > b ? 1 : 0,
	)) {
		const lines = text.split("\n");
		let owner: string | undefined;
		let pending = false;
		let inComment = false;
		for (const line of lines) {
			if (inComment || line.trimStart().startsWith("/*")) {
				if (line.includes("@experimental")) pending = true;
				inComment = !line.includes("*/");
				continue;
			}
			const ownerMatch = OWNER.exec(line);
			if (pending && line.trim() !== "") {
				const top = TOP_LEVEL.exec(line);
				const member = top ? null : MEMBER.exec(line);
				const name = top?.[1] ?? member?.[1];
				if (!name)
					throw new Error(
						`${file}: @experimental tag on a line no declaration name could be read from: ${line.trim()}`,
					);
				tags.push(top ? { file, name } : { file, owner, name });
				pending = false;
			}
			if (ownerMatch) owner = ownerMatch[1] ?? ownerMatch[2];
			else if (line.startsWith("}")) owner = undefined;
		}
	}
	return tags;
}
