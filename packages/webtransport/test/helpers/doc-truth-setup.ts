import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const PROJECT_ROOT = join(import.meta.dir, "..", "..", "..", "..");
export const COMMIT = "0123456789abcdef0123456789abcdef01234567";

/** Producer workflows written into every doc-truth fixture root. */
export const WORKFLOWS: Record<string, string> = {
	"test.yml": `name: test
on: push
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: release-evidence-native-gates-\${{ matrix.os }}
`,
	"iwa.yml": `name: iwa
on: workflow_dispatch
jobs:
  iwa-interop:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        with:
          name: iwa-proof-\${{ github.sha }}
`,
};

export function producer(file: string, jobs: string[], artifact: string) {
	return {
		workflow: `.github/workflows/${file}`,
		workflowSha256: createHash("sha256")
			.update(WORKFLOWS[file] as string)
			.digest("hex"),
		jobs,
		artifact,
	};
}

/** The exact hosted-H7 contract every operator doc has to carry verbatim. */
export const H7_CONTRACT = [
	"### H7 hosted closure lane",
	"",
	"Dispatch `soak-long` from the immutable tag",
	"`refs/tags/h7-batch-delivery-<candidate-sha>` with duration_hours=2,",
	"runner_type=self-hosted, runner_mode=dedicated, segment_index=1,",
	"segment_count=1, datagram_batch=64, rss_ceiling_mb=1750,",
	"committed_abort_mb=2200, and heap_debug=0. The run identity is",
	"`soak-long-<campaign_seed>`.",
	"",
	"The workload is fixed and preregistered: runner_profile=h7-fixed-large,",
	"sessions=500, datagrams_per_sec=500, streams_per_sec=5. The runner must",
	"provide at least 5 CPUs and 8 GiB of memory; an under-capacity runner",
	"fails closed rather than downscaling the load, because a downscaled run is",
	"evidence for a different workload than the claim names.",
	"",
	"Acceptance is the fail-closed `verify-h7-hosted` mode run against the same",
	"candidate SHA. This lane supplements the release soak policy: it",
	"does not replace the 24h/72h release soak.",
].join("\n");

/** Every token the policy must require in all three operator docs. */
export const H7_REQUIRED_TOKENS = [
	"H7 hosted closure lane",
	"duration_hours=2",
	"runner_type=self-hosted",
	"runner_mode=dedicated",
	"datagram_batch=64",
	"rss_ceiling_mb=1750",
	"soak-long-<campaign_seed>",
	"runner_profile=h7-fixed-large",
	"sessions=500",
	"datagrams_per_sec=500",
	"streams_per_sec=5",
	"at least 5 CPUs and 8 GiB",
	"fails closed rather than downscaling",
	"refs/tags/h7-batch-delivery-<candidate-sha>",
	"verify-h7-hosted",
	"does not replace the 24h/72h release soak",
] as const;

export const H7_DOCS = [
	"docs/CI.md",
	"docs/RELEASE_CHECKLIST.md",
	"tools/load/README.md",
] as const;

export type Fixture = ReturnType<typeof validStatus>;

export function getAt<T>(items: T[], index: number): T {
	const item = items[index];
	if (!item) throw new Error(`fixture item ${index} is missing`);
	return item;
}

export function manifestEntry(id: string, claimId: string) {
	return {
		id,
		claimIds: [claimId],
		asset: `evidence-${id}.json`,
		size: 64,
		sha256: "a".repeat(64),
		commit: COMMIT,
		status: "passed",
		producer: { kind: "local", description: "doc-truth fixture" },
		createdAt: "2026-10-29T00:00:00.000Z",
		files: [{ name: `${id}.json`, size: 64, sha256: "a".repeat(64) }],
	};
}

export function validStatus() {
	return {
		schemaVersion: 2,
		candidate: { commit: COMMIT, readiness: "pending" },
		registry: {
			schemaVersion: 1,
			claims: [
				{
					id: "native-local",
					surface: "native",
					gaRequired: true,
					proof: {
						kind: "command-records",
						files: [{ match: "commands/*.json", schema: "command-record" }],
					},
					producers: [
						producer("test.yml", ["test"], "release-evidence-native-gates-*"),
					] as Record<string, unknown>[] | undefined,
				},
				{
					id: "wasm-browser",
					surface: "wasm",
					gaRequired: true,
					proof: {
						kind: "iwa-proof",
						files: [{ match: "evidence*.json", schema: "iwa-evidence" }],
					},
					producers: [producer("iwa.yml", ["iwa-interop"], "iwa-proof-*")] as
						| Record<string, unknown>[]
						| undefined,
				},
			],
		},
		manifest: {
			schemaVersion: 1,
			repository: "example/webtransport-bun",
			packageVersion: "1.0.0",
			candidate: { commit: COMMIT, tag: "v1.0.0-rc.2" },
			claimRegistrySha256: "b".repeat(64),
			promotion: null as null | Record<string, unknown>,
			entries: [
				manifestEntry("native-bun-linux", "native-local"),
				manifestEntry("wasm-iwa", "wasm-browser"),
			],
		},
		claims: [
			{
				id: "native-local",
				surface: "native",
				status: "passed",
				evidenceIds: ["native-bun-linux"],
				gaRequired: true,
			},
			{
				id: "wasm-browser",
				surface: "wasm",
				status: "passed",
				evidenceIds: ["wasm-iwa"],
				gaRequired: true,
			},
		],
		surfaces: {
			native: { stability: "candidate", requiredClaims: ["native-local"] },
			wasm: { stability: "candidate", requiredClaims: ["wasm-browser"] },
		},
		support: {
			claimed: [{ runtime: "bun-1.3.9", os: "linux", arch: "x64" }],
			tested: [
				{
					runtime: "bun-1.3.9",
					os: "linux",
					arch: "x64",
					evidenceIds: ["native-bun-linux"],
				},
			],
		},
	};
}

export function createDocTruthRunner() {
	const roots: string[] = [];
	const cleanup = () => {
		for (const root of roots.splice(0)) {
			rmSync(root, { recursive: true, force: true });
		}
	};

	function preparePolicy(mutate?: (fixture: Fixture, root: string) => void) {
		const root = mkdtempSync(join(tmpdir(), "wt-doc-truth-"));
		roots.push(root);
		mkdirSync(join(root, "docs"), { recursive: true });
		mkdirSync(join(root, "crates", "core", "src", "engine"), {
			recursive: true,
		});
		mkdirSync(join(root, "crates", "native", "src"), { recursive: true });
		mkdirSync(join(root, "packages", "webtransport"), { recursive: true });
		mkdirSync(join(root, "tools", "load"), { recursive: true });
		mkdirSync(join(root, ".github", "workflows"), { recursive: true });
		for (const [file, text] of Object.entries(WORKFLOWS))
			writeFileSync(join(root, ".github", "workflows", file), text);

		const fixture = validStatus();
		writeFileSync(
			join(root, "README.md"),
			[
				"Canonical release truth: docs/release-status.json.",
				"This README describes candidate surfaces, not stable/GA.",
				"Candidate support remains unclaimed until release evidence passes.",
				"Readiness remains pending in docs/release-status.json.",
			].join("\n"),
		);
		writeFileSync(
			join(root, "docs", "ARCHITECTURE.md"),
			[
				"The server runtime uses `Builder::new_multi_thread().worker_threads(2)`.",
				"WEBTRANSPORT_NATIVE_SERVER_WORKERS overrides the server count with 1..=1024.",
				"The client runtime uses `Builder::new_multi_thread().worker_threads(1)`.",
				"readDatagram, readDatagramBatch, sendDatagram, and discardDatagram run on the N-API runtime and must not be wrapped in `server_runtime().spawn`.",
				"Client single and batch reads stay on the N-API executor without `client_runtime().spawn`.",
			].join("\n"),
		);
		writeFileSync(
			join(root, "docs", "OPERATIONS.md"),
			"## Native server threads\n\n`WEBTRANSPORT_NATIVE_SERVER_WORKERS`: 1 to 1024.\n\n## Unsupported tuning knobs\n",
		);
		writeFileSync(
			join(root, "crates", "native", "src", "session_napi.rs"),
			`impl SessionHandle {
	    pub fn send_datagram(&self, env: Env, data: Buffer) -> Result<JsObject> {
	        env.spawn_settled(UNSETTLED, async move { send_datagram_for_session(&id, &bytes).await })
	    }
	    pub fn read_datagram(&self, env: Env) -> Result<JsObject> {
	        let id = self.id.clone();
	        env.spawn_settled(UNSETTLED, async move {
	            Ok(read_datagram_for_session(&id).await?.map(PayloadBuffer::from))
	        })
	    }
	    pub fn read_datagram_batch(&self, env: Env, max: u32) -> Result<JsObject> {
	        env.spawn_settled(UNSETTLED, async move {
	            Ok(read_datagram_batch_for_session(&id, max).await?.map(|batch| batch))
	        })
	    }
	    pub fn discard_datagram(&self, env: Env, timeout_ms: Option<u32>) -> Result<JsObject> {
	        env.spawn_settled(UNSETTLED, async move { discard_datagram_for_session(&id, timeout).await })
	    }
	}`,
		);
		const client = join(root, "crates", "native", "src", "client");
		mkdirSync(client, { recursive: true });
		writeFileSync(
			join(client, "session_handle.rs"),
			`impl ClientSessionHandle {
    pub fn read_datagram(&self, env: Env) -> Result<JsObject> {
        self.read_datagram_inner(env)
    }
    pub fn read_datagram_batch(&self, env: Env, max: u32) -> Result<JsObject> {
        self.read_datagram_batch_inner(env, max)
    }
    pub fn send_datagram(&self, env: Env, data: Buffer) -> Result<JsObject> {
        self.send_datagram_inner(env, data)
    }
    pub fn send_datagram_batch(&self, env: Env, data: Vec<Uint8Array>, elapsed_ms: Option<u32>) -> Result<JsObject> {
        self.send_datagram_batch_inner(env, data, elapsed_ms)
    }
}`,
		);
		writeFileSync(
			join(client, "session_ops.rs"),
			`impl ClientSessionHandle {
    pub(super) fn read_datagram_inner(&self, env: Env) -> Result<JsObject> {
        let state = self.datagram_read_state();
        // client_runtime().spawn would add an unnecessary hop.
        env.spawn_settled(UNSETTLED, async move { Ok(state.read_one().await) })
    }
    pub(super) fn read_datagram_batch_inner(&self, env: Env, max: u32) -> Result<JsObject> {
        let state = self.datagram_read_state();
        env.spawn_settled(UNSETTLED, async move { Ok(state.read_batch(max).await) })
    }
    pub(super) fn wait_draining_inner(&self, env: Env) -> Result<JsObject> {
        env.spawn_settled(UNSETTLED, async move { client_runtime().spawn(drain()).await })
    }
    pub(super) fn send_datagram_inner(&self, env: Env, data: Buffer) -> Result<JsObject> {
        env.spawn_settled(UNSETTLED, async move { send_one(data).await })
    }
    pub(super) fn send_datagram_batch_inner(&self, env: Env, data: Vec<Uint8Array>, elapsed_ms: Option<u32>) -> Result<JsObject> {
        env.spawn_settled(UNSETTLED, async move { send_batch(data, elapsed_ms).await })
    }
}`,
		);
		writeFileSync(
			join(root, "docs", "FAQ.md"),
			"Not yet. Current evidence is recorded in docs/release-status.json.",
		);
		writeFileSync(
			join(root, "docs", "COMPATIBILITY.md"),
			"These are configured 1.0 release targets. See docs/release-status.json.",
		);
		writeFileSync(
			join(root, "docs", "CI.md"),
			[
				"The release blocks on fuzz and package-consumers.",
				"The soak-long workflow offers 1h/2h/24h/72h modes.",
				"",
				H7_CONTRACT,
			].join("\n"),
		);
		writeFileSync(
			join(root, "docs", "RELEASE_CHECKLIST.md"),
			[
				"Required release gates: fuzz and package-consumers.",
				"GitHub-hosted campaigns use segment_count=5 for 24h and",
				"segment_count=15 for 72h; self-hosted 24h and 72h campaigns use",
				"segment_count=1.",
				"",
				H7_CONTRACT,
			].join("\n"),
		);
		writeFileSync(
			join(root, "tools", "load", "README.md"),
			[
				"`soak.ts` is a legacy local diagnostic (30-minute, 500-session) and is",
				"not part of any hosted campaign.",
				"The soak-long workflow offers 1h/2h/24h/72h modes.",
				"",
				H7_CONTRACT,
			].join("\n"),
		);
		writeFileSync(
			join(root, "docs", "RELEASE_1.0_HARDENING_PLAN.md"),
			"Historical plan (superseded). See docs/release-status.json.",
		);
		writeFileSync(
			join(root, "packages", "webtransport", "README.md"),
			[
				"# @webtransport-bun/webtransport",
				"Release status: https://github.com/vmeansdev/webtransport-bun/blob/main/docs/RELEASE_1.0_STATUS.md",
				"bun add @webtransport-bun/webtransport",
			].join("\n"),
		);
		writeFileSync(
			join(root, "crates", "core", "src", "engine", "runtimes.rs"),
			`pub(crate) const DEFAULT_SERVER_WORKER_THREADS: usize = 2;
	fn parse_server_worker_threads(raw: Option<&str>) -> Result<usize, ()> {
	  let Some(raw) = raw else {
	    return Ok(DEFAULT_SERVER_WORKER_THREADS);
	  };
	  match raw.parse::<usize>() {
	    Ok(n) if (1..=1024).contains(&n) => Ok(n),
	    _ => Err(()),
	  }
	}
	pub(crate) fn server_worker_threads() -> usize {
	  let raw = crate::process::knob("WEBTRANSPORT_NATIVE_SERVER_WORKERS");
	  match parse_server_worker_threads(raw.as_deref()) {
	    Ok(n) => n,
	    Err(()) => {
	      warn_invalid_knob("WEBTRANSPORT_NATIVE_SERVER_WORKERS must be an integer 1..=1024", "2");
	      DEFAULT_SERVER_WORKER_THREADS
	    }
	  }
	}
	fn build_server_runtime() -> std::io::Result<Runtime> {
	  tokio::runtime::Builder::new_multi_thread()
	    .worker_threads(threads.unwrap_or_else(server_worker_threads))
	    .thread_name("wt-server")
	    .build()
	}
	fn build_client_runtime() -> std::io::Result<Runtime> {
	  tokio::runtime::Builder::new_multi_thread()
	    .worker_threads(1)
	    .thread_name("wt-client")
	    .build()
	}`,
		);
		mutate?.(fixture, root);
		const { manifest, registry, ...status } = fixture;
		writeFileSync(
			join(root, "docs", "release-claims.json"),
			JSON.stringify(registry),
		);
		writeFileSync(
			join(root, "docs", "release-status.json"),
			JSON.stringify(status),
		);
		writeFileSync(
			join(root, "docs", "release-evidence-manifest.json"),
			JSON.stringify(manifest),
		);

		return root;
	}

	function runPreparedPolicy(root: string, deadline?: number) {
		return runBoundedCommand(
			process.execPath,
			["scripts/check-doc-truth.ts"],
			{
				cwd: PROJECT_ROOT,
				env: {
					...process.env,
					CHECK_DOC_TRUTH_ROOT: root,
					CHECK_DOC_TRUTH_ROOT_UNSAFE_TEST_SEAM: "1",
				},
			},
			deadline,
		);
	}
	function runPolicy(mutate?: (fixture: Fixture, root: string) => void) {
		return runPreparedPolicy(preparePolicy(mutate));
	}

	return { runPolicy, preparePolicy, runPreparedPolicy, cleanup };
}

type CommandOptions = { cwd: string; env: NodeJS.ProcessEnv };
type CommandDependencies = {
	now: () => number;
	spawn: typeof spawnSync;
};
export function runBoundedCommand(
	command: string,
	args: string[],
	options: CommandOptions,
	deadline?: number,
	deps: CommandDependencies = {
		now: () => performance.now(),
		spawn: spawnSync,
	},
) {
	const start = deps.now();
	// Reserve time for fixture restoration and cleanup within the shared budget.
	const remaining =
		deadline === undefined ? undefined : Math.floor(deadline - start - 250);
	if (remaining !== undefined && remaining <= 0)
		throw new Error(
			`doc-truth budget exhausted before spawn; elapsed=${start}`,
		);
	const result = deps.spawn(command, args, {
		...options,
		encoding: "utf8",
		...(remaining === undefined
			? {}
			: { timeout: remaining, killSignal: "SIGKILL" }),
	});
	const elapsed = deps.now() - start;
	if (result.error || result.signal || result.status === null)
		throw new Error(
			`doc-truth infrastructure failure after ${elapsed}ms: status=${result.status} signal=${result.signal} error=${result.error?.message ?? "none"} stdout=${result.stdout} stderr=${result.stderr}`,
		);
	if (deadline !== undefined && deps.now() >= deadline)
		throw new Error(`doc-truth shared deadline exceeded after ${elapsed}ms`);
	return result;
}
