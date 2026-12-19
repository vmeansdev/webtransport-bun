/**
 * Module hooks that let Node run the package's TypeScript sources as Bun
 * does: with `--experimental-transform-types`, a relative `.js` import
 * resolves to the `.ts` file beside it when there is one. Registered by
 * node-ts-register.mjs.
 */
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

export async function resolve(specifier, context, next) {
	if (
		specifier.endsWith(".js") &&
		specifier.startsWith(".") &&
		context.parentURL
	) {
		const source = new URL(`${specifier.slice(0, -3)}.ts`, context.parentURL);
		if (existsSync(fileURLToPath(source))) return next(source.href, context);
	}
	return next(specifier, context);
}
