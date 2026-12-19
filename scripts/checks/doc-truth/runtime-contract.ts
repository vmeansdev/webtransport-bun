import { relative } from "node:path";
import {
	ARCHITECTURE_PATH,
	CLIENT_SESSION_HANDLE_PATH,
	CLIENT_SESSION_OPS_PATH,
	ROOT,
	RUNTIME_SOURCE_PATH,
	SESSION_NAPI_SOURCE_PATH,
} from "./inputs.ts";
import { readText, report } from "./report.ts";

// Each runtime pins its own worker count. The server runs two as headroom on
// top of the delivery-path fix; the client is unmeasured and stays at one. See
// the threading-model section of docs/ARCHITECTURE.md.
//
// The server count is no longer a literal in the constructor: a measurement
// campaign needs to A/B another value, so it resolves through
// `server_worker_threads()`. Nothing is loosened by that — the pin moved to
// the resolver, which must still name 2 as the default, must still refuse to
// derive the count from the host, and must still bound the override. The
// client remains a hardcoded literal.
export const RUNTIME_CONTRACTS = [
	{
		name: "RUNTIME",
		threadName: "wt-server",
		workers: 2,
		workerExpr: "server_worker_threads()",
	},
	{
		name: "CLIENT_RUNTIME",
		threadName: "wt-client",
		workers: 1,
		workerExpr: "1",
	},
] as const;

// `server_worker_threads()` is the only thing standing between the documented
// default and whatever the environment says, so pin its shape directly.
export const SERVER_WORKERS_ENV = "WEBTRANSPORT_NATIVE_SERVER_WORKERS";
/** The two functions that together decide the server's worker count. */
export const SERVER_WORKERS_RESOLVER_FNS = [
	"fn parse_server_worker_threads",
	"fn server_worker_threads",
] as const;
export const SERVER_WORKERS_REQUIRED_SOURCE = [
	"pub(crate) const DEFAULT_SERVER_WORKER_THREADS: usize = 2;",
	`std::env::var("${SERVER_WORKERS_ENV}")`,
	"(1..=8).contains(&n)",
	// An invalid override warns once and falls back to the default; it never
	// clamps and never aborts the process.
	"warn_invalid_knob(",
] as const;

export function exactConstructor(workers: number): string {
	return `Builder::new_multi_thread().worker_threads(${workers})`;
}

export function runtimeBlock(
	source: string,
	name: "RUNTIME" | "CLIENT_RUNTIME",
): string {
	const start = source.indexOf(`static ${name}:`);
	if (start < 0) return "";
	const end = source.indexOf("\n});", start);
	return source.slice(start, end < 0 ? source.length : end + 4);
}

/**
 * Body of the first `fn` whose signature starts with `signature`, braces
 * matched. Doc comments sit above the signature and so are excluded, which
 * matters: the prose above these functions legitimately names
 * `available_parallelism()` as the thing they must not do.
 */
export function fnBody(source: string, signature: string): string {
	// `signature(` and not just `signature`: a bare prefix match would happily
	// accept `fn parse_server_worker_threads_DISABLED` as the real thing.
	const at = source.indexOf(`${signature}(`);
	if (at < 0) return "";
	const open = source.indexOf("{", at);
	if (open < 0) return "";
	let depth = 0;
	for (let i = open; i < source.length; i += 1) {
		if (source[i] === "{") depth += 1;
		else if (source[i] === "}") {
			depth -= 1;
			if (depth === 0) return source.slice(open, i + 1);
		}
	}
	return "";
}

export function checkRuntimeContract(): void {
	const architecture = readText(ARCHITECTURE_PATH);
	const source = readText(RUNTIME_SOURCE_PATH);
	if (architecture === undefined || source === undefined) return;
	for (const { name, threadName, workers, workerExpr } of RUNTIME_CONTRACTS) {
		const runtimeConstructor = exactConstructor(workers);
		if (!architecture.includes(runtimeConstructor)) {
			report(
				relative(ROOT, ARCHITECTURE_PATH),
				`must state the exact runtime constructor ${runtimeConstructor} for ${name}`,
			);
		}
		const block = runtimeBlock(source, name);
		if (!block) {
			report(relative(ROOT, RUNTIME_SOURCE_PATH), `missing ${name} runtime`);
			continue;
		}
		const escapedExpr = workerExpr.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
		if (
			!new RegExp(
				`Builder::new_multi_thread\\(\\)\\s*\\.worker_threads\\(${escapedExpr}\\)`,
				"s",
			).test(block) ||
			block.includes("new_current_thread")
		) {
			report(
				relative(ROOT, RUNTIME_SOURCE_PATH),
				`${name} must build its runtime as Builder::new_multi_thread().worker_threads(${workerExpr})`,
			);
		}
		// Every measured alternative to the documented count was worse, so no
		// runtime may size itself from the host it happens to land on.
		if (/available_parallelism/.test(block)) {
			report(
				relative(ROOT, RUNTIME_SOURCE_PATH),
				`${name} must not derive its worker count from the host`,
			);
		}
		if (!block.includes(`.thread_name("${threadName}")`)) {
			report(
				relative(ROOT, RUNTIME_SOURCE_PATH),
				`${name} must retain dedicated thread name ${threadName}`,
			);
		}
	}
	// The server's literal moved into the resolver, so the resolver carries the
	// contract now: default 2, bounded 1..=8, fail closed on anything else.
	for (const required of SERVER_WORKERS_REQUIRED_SOURCE) {
		if (!source.includes(required)) {
			report(
				relative(ROOT, RUNTIME_SOURCE_PATH),
				`server_worker_threads() must contain ${required}`,
			);
		}
	}
	// Those substrings only prove the constant is DECLARED. The count is
	// decided inside the resolver, so the resolver bodies are what must be
	// free of host derivation and what must actually USE the constant —
	// otherwise `DEFAULT_SERVER_WORKER_THREADS` can sit there unreferenced
	// while the unset branch returns `available_parallelism()`.
	const resolverBodies = SERVER_WORKERS_RESOLVER_FNS.map((signature) => {
		const body = fnBody(source, signature);
		if (!body)
			report(
				relative(ROOT, RUNTIME_SOURCE_PATH),
				`missing ${signature} — the server worker count has no pinned resolver`,
			);
		return body;
	}).join("\n");
	if (/available_parallelism/.test(resolverBodies)) {
		report(
			relative(ROOT, RUNTIME_SOURCE_PATH),
			"server_worker_threads() must not derive its worker count from the host",
		);
	}
	// `Ok(...)`, not the bare name: the invalid-value fallback also names the
	// constant, and must not satisfy the unset-branch requirement on its own.
	if (!resolverBodies.includes("Ok(DEFAULT_SERVER_WORKER_THREADS)")) {
		report(
			relative(ROOT, RUNTIME_SOURCE_PATH),
			"server_worker_threads() must return DEFAULT_SERVER_WORKER_THREADS when the override is unset, not merely declare it",
		);
	}
	if (!architecture.includes(SERVER_WORKERS_ENV)) {
		report(
			relative(ROOT, ARCHITECTURE_PATH),
			`must document the ${SERVER_WORKERS_ENV} override of the server worker count`,
		);
	}
	if (/with no environment override/i.test(architecture)) {
		report(
			relative(ROOT, ARCHITECTURE_PATH),
			`contradicts ${SERVER_WORKERS_ENV} by claiming "with no environment override". Describe the default (2) and the unsupported internal ${SERVER_WORKERS_ENV} knob consistently.`,
		);
	}
}

// Match the actual method, not everything through the next "pub fn". Client
// delegates use pub(super), and unrelated lifecycle work may legitimately hop.
// Ignore comments and string literals before counting braces or matching calls.
function datagramSource(path: string): string {
	return (readText(path) ?? "")
		.replace(/\/\/[^\n]*|\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\])*"/g, " ")
		.replace(/\s+/g, "");
}

function directBody(
	source: string,
	path: string,
	visibility: string,
	name: string,
): string {
	const signature = `${visibility}fn${name}`;
	const body = fnBody(source, signature);
	const file = relative(ROOT, path);
	if (!body || !source.includes(`${signature}(&self,env:Env`)) {
		report(file, `missing ${name} entry point with N-API Env`);
		return "";
	}
	if (/RUNTIME\.spawn|\.spawn\(|::spawn\(|\.spawn_on_runtime\(/.test(body)) {
		report(
			file,
			`${name} must not hop onto the ${path === SESSION_NAPI_SOURCE_PATH ? "server" : "client"} runtime: keep datagram work on the N-API executor`,
		);
	}
	return body;
}

const CLIENT_DATAGRAMS = [
	["read_datagram", "env", "state.read_one().await"],
	["read_datagram_batch", "env,max", "state.read_batch(max).await"],
	["send_datagram", "env,data", ""],
	["send_datagram_batch", "env,data,elapsed_ms", ""],
] as const;

export function checkDatagramDeliveryPath(): void {
	const architecture = readText(ARCHITECTURE_PATH) ?? "";
	const source = datagramSource(SESSION_NAPI_SOURCE_PATH);
	const handle = datagramSource(CLIENT_SESSION_HANDLE_PATH);
	const ops = datagramSource(CLIENT_SESSION_OPS_PATH);
	if (!/must\s+not be wrapped in `RUNTIME\.spawn`/.test(architecture)) {
		report(
			relative(ROOT, ARCHITECTURE_PATH),
			"must document that readDatagram, readDatagramBatch, sendDatagram, and discardDatagram run on the N-API runtime and must not be wrapped in `RUNTIME.spawn`",
		);
	}
	if (!/without\s+`CLIENT_RUNTIME\.spawn`/.test(architecture)) {
		report(
			relative(ROOT, ARCHITECTURE_PATH),
			"must document client datagram delivery without `CLIENT_RUNTIME.spawn`",
		);
	}
	for (const [name, label] of [
		["send_datagram", "sendDatagram"],
		["read_datagram", "readDatagram"],
		["read_datagram_batch", "readDatagramBatch"],
		["discard_datagram", "discardDatagram"],
	] as const) {
		if (!architecture.includes(label)) {
			report(
				relative(ROOT, ARCHITECTURE_PATH),
				`must name ${label} in the no-hop delivery contract`,
			);
		}
		const body = directBody(source, SESSION_NAPI_SOURCE_PATH, "pub", name);
		if (
			body &&
			!/env\.spawn_settled\(UNSETTLED,|self\.spawn_counted\(env,AsyncOpKind::Datagram,/.test(
				body,
			)
		) {
			report(
				relative(ROOT, SESSION_NAPI_SOURCE_PATH),
				`${name} must dispatch on the N-API executor`,
			);
		}
	}
	for (const [name, args, read] of CLIENT_DATAGRAMS) {
		const delegate = `${name}_inner`;
		const wrapper = directBody(handle, CLIENT_SESSION_HANDLE_PATH, "pub", name);
		if (wrapper && wrapper !== `{self.${delegate}(${args})}`) {
			report(
				relative(ROOT, CLIENT_SESSION_HANDLE_PATH),
				`${name} must delegate directly to ${delegate}`,
			);
		}
		const body = directBody(
			ops,
			CLIENT_SESSION_OPS_PATH,
			"pub(super)",
			delegate,
		);
		if (!body) continue;
		const dispatch = "env.spawn_settled(UNSETTLED,asyncmove{";
		if (!body.includes(dispatch) || !body.endsWith("})}")) {
			report(
				relative(ROOT, CLIENT_SESSION_OPS_PATH),
				`${delegate} must return env.spawn_settled directly`,
			);
		}
		if (read && !body.includes(`${dispatch}Ok(${read}`)) {
			report(
				relative(ROOT, CLIENT_SESSION_OPS_PATH),
				`${delegate} must await ${read} directly on the N-API executor`,
			);
		}
	}
}
