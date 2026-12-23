/**
 * `node --experimental-transform-types --import <this file>` runs the
 * package's TypeScript sources; Node runs it again in every worker, which
 * registers the hooks there too.
 */
import { register } from "node:module";

register("./node-ts-hooks.mjs", import.meta.url);
