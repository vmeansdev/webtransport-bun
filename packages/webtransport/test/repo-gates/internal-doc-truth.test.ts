import { afterEach, describe, expect, it } from "bun:test";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
	createDocTruthRunner,
	getAt,
	WORKFLOWS,
} from "../helpers/doc-truth-setup";

const { runPolicy, cleanup } = createDocTruthRunner();
afterEach(cleanup);

describe("documentation truth policy", () => {
	it("accepts commit-bound claims, tested support, and the exact runtime contract", () => {
		const result = runPolicy();
		expect(result.status, result.stderr).toBe(0);
		expect(result.stdout).toContain("documentation truth check passed");
	});

	it("rejects a passed status claim without an evidence ID", () => {
		const result = runPolicy((fixture) => {
			getAt(fixture.claims, 0).evidenceIds = [];
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("status claim has no evidence ID");
	});

	it("rejects evidence recorded for a different candidate commit", () => {
		const result = runPolicy((fixture) => {
			const other = "abcdef0123456789abcdef0123456789abcdef01";
			fixture.manifest.candidate.commit = other;
			for (const entry of fixture.manifest.entries) entry.commit = other;
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"differs from the evidence manifest candidate",
		);
		expect(result.stderr).toContain("differs from candidate commit");
	});

	it("rejects a manifest entry that breaks the manifest contract", () => {
		const result = runPolicy((fixture) => {
			getAt(fixture.manifest.entries, 0).sha256 = "not-a-digest";
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("sha256: must be lowercase hex sha256");
	});

	it("rejects a claim citing evidence recorded for a different claim", () => {
		const result = runPolicy((fixture) => {
			getAt(fixture.claims, 0).evidenceIds = ["wasm-iwa"];
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"evidence wasm-iwa is not recorded as evidence for native-local",
		);
	});

	it("rejects a status file that downgrades a pinned gate", () => {
		const result = runPolicy((fixture) => {
			getAt(fixture.claims, 0).gaRequired = false;
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"native-local gaRequired must be true as pinned in docs/release-claims.json",
		);
	});

	it("rejects a claim the registry does not pin, and a missing pinned claim", () => {
		const result = runPolicy((fixture) => {
			getAt(fixture.claims, 1).id = "wasm-renamed";
			fixture.surfaces.wasm.requiredClaims = ["wasm-renamed"];
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("is missing pinned claim wasm-browser");
		expect(result.stderr).toContain("wasm-renamed is not a pinned claim");
	});

	describe("requires every machine claim's producer to be a reviewed workflow job that uploads its artifact", () => {
		it("rejects a missing producer", () => {
			const missing = runPolicy((fixture) => {
				delete getAt(fixture.registry.claims, 0).producers;
			});
			expect(missing.status).toBe(1);
			expect(missing.stderr).toContain("must name its CI producer");
		});
		it("rejects a unknown workflow", () => {
			const unknown = runPolicy((fixture) => {
				const policy = getAt(fixture.registry.claims, 0).producers?.[0] ?? {};
				policy.workflow = ".github/workflows/scratch.yml";
			});
			expect(unknown.status).toBe(1);
			expect(unknown.stderr).toContain(
				"workflow .github/workflows/scratch.yml does not exist",
			);
		});
		it("rejects a stale workflow digest", () => {
			const stale = runPolicy((_fixture, root) => {
				writeFileSync(
					join(root, ".github", "workflows", "test.yml"),
					`${WORKFLOWS["test.yml"]}# edited\n`,
				);
			});
			expect(stale.status).toBe(1);
			expect(stale.stderr).toContain(
				".github/workflows/test.yml changed since it was registered",
			);
		});
		it("rejects a wrong job", () => {
			const job = runPolicy((fixture) => {
				const policy = getAt(fixture.registry.claims, 0).producers?.[0] ?? {};
				policy.jobs = ["lint"];
			});
			expect(job.status).toBe(1);
			expect(job.stderr).toContain(
				".github/workflows/test.yml has no job lint",
			);
		});
		it("rejects a wrong artifact name", () => {
			const artifact = runPolicy((fixture) => {
				const policy = getAt(fixture.registry.claims, 1).producers?.[0] ?? {};
				policy.artifact = "iwa-other-*";
			});
			expect(artifact.status).toBe(1);
			expect(artifact.stderr).toContain(
				"no iwa-interop job in .github/workflows/iwa.yml uploads an artifact named like iwa-other-*",
			);
		});
	});

	it("ties readiness to the manifest promotion lock", () => {
		const ready = runPolicy((fixture) => {
			fixture.candidate.readiness = "ready";
		});
		expect(ready.status).toBe(1);
		expect(ready.stderr).toContain(
			"ready exactly when the evidence manifest carries a promotion lock",
		);
	});

	it("rejects the retired in-status evidence list", () => {
		const result = runPolicy((fixture) => {
			Object.assign(fixture, { evidence: [] });
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("release-status.evidence: is retired");
	});

	it("rejects calling the wasm surface stable before every required gate passes", () => {
		const result = runPolicy((fixture) => {
			fixture.surfaces.wasm.stability = "stable";
			getAt(fixture.claims, 1).status = "pending";
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"wasm is called stable before required gate wasm-browser passes",
		);
	});

	it("rejects architecture text that contradicts the exact Tokio constructor", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "docs", "ARCHITECTURE.md"),
				"Both runtimes use `Builder::new_current_thread()`.",
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"must state the exact runtime constructor Builder::new_multi_thread().worker_threads(2) for the server runtime",
		);
		expect(result.stderr).toContain(
			"must state the exact runtime constructor Builder::new_multi_thread().worker_threads(1) for the client runtime",
		);
	});

	it("rejects source that drifts from the exact documented Tokio constructor", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "crates", "core", "src", "engine", "runtimes.rs"),
				readFileSync(
					join(root, "crates", "core", "src", "engine", "runtimes.rs"),
					"utf8",
				).replace(
					"Builder::new_multi_thread()",
					"Builder::new_current_thread()",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"the server runtime must build its runtime as Builder::new_multi_thread().worker_threads(threads.unwrap_or_else(server_worker_threads))",
		);
	});

	// Regression: one server worker discards 80-95% of datagrams under load.
	// If this test starts passing with worker_threads(1), the gate has stopped
	// protecting the mitigation.
	it("rejects a server runtime that reverts to a single worker", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "core", "src", "engine", "runtimes.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					".worker_threads(threads.unwrap_or_else(server_worker_threads))",
					".worker_threads(1)",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"the server runtime must build its runtime as Builder::new_multi_thread().worker_threads(threads.unwrap_or_else(server_worker_threads))",
		);
	});

	it("rejects a server resolver whose default reverts to a single worker", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "core", "src", "engine", "runtimes.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"DEFAULT_SERVER_WORKER_THREADS: usize = 2;",
					"DEFAULT_SERVER_WORKER_THREADS: usize = 1;",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"server_worker_threads() must contain pub(crate) const DEFAULT_SERVER_WORKER_THREADS: usize = 2;",
		);
	});

	for (const [name, text, complaint] of [
		[
			"drops the supported worker setting",
			"## Native server threads\n",
			"must document the supported WEBTRANSPORT_NATIVE_SERVER_WORKERS",
		],
		[
			"calls the supported worker setting unsupported",
			"## Native server threads\n\nWEBTRANSPORT_NATIVE_SERVER_WORKERS\n\n## Unsupported tuning knobs\n\nWEBTRANSPORT_NATIVE_SERVER_WORKERS\n",
			"lists the supported WEBTRANSPORT_NATIVE_SERVER_WORKERS",
		],
	] as const) {
		it(`rejects an operations guide that ${name}`, () => {
			const result = runPolicy((_fixture, root) => {
				writeFileSync(join(root, "docs", "OPERATIONS.md"), text);
			});
			expect(result.status).toBe(1);
			expect(result.stderr).toContain(complaint);
		});
	}

	it("rejects architecture text that documents a single server worker", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "docs", "ARCHITECTURE.md");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"worker_threads(2)",
					"worker_threads(1)",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"must state the exact runtime constructor Builder::new_multi_thread().worker_threads(2) for the server runtime",
		);
	});

	// Regression: the server_runtime().spawn hop put every delivery on the server
	// runtime's injection queue, capping datagram delivery near 5,000/s with
	// 95% dropped. If this test stops failing, the hop can come back unnoticed.
	it("rejects a datagram read that hops back onto the server runtime", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "native", "src", "session_napi.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"Ok(read_datagram_for_session(&id).await?.map(PayloadBuffer::from))",
					"server_runtime().spawn(async move { read_datagram_for_session(&id).await }).await.map_err(wt_from_upstream_error)?",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"read_datagram must not hop onto the server runtime",
		);
	});

	it("rejects a datagram batch read that hops back onto the server runtime", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "native", "src", "session_napi.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"Ok(read_datagram_batch_for_session(&id, max).await?.map(|batch| batch))",
					"server_runtime().spawn(async move { read_datagram_batch_for_session(&id, max).await }).await.map_err(wt_from_upstream_error)?",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"read_datagram_batch must not hop onto the server runtime",
		);
	});

	it("rejects a datagram send that hops back onto the server runtime", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "native", "src", "session_napi.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"env.spawn_settled(UNSETTLED, async move { send_datagram_for_session(&id, &bytes).await })",
					"env.spawn_settled(UNSETTLED, async move { server_runtime().spawn(async move { send_datagram_for_session(&id, &bytes).await }).await })",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"send_datagram must not hop onto the server runtime",
		);
	});

	it("rejects a per-datagram discard that hops back onto the server runtime", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "native", "src", "session_napi.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"env.spawn_settled(UNSETTLED, async move { discard_datagram_for_session(&id, timeout).await })",
					"env.spawn_settled(UNSETTLED, async move { server_runtime().spawn(async move { discard_datagram_for_session(&id, timeout).await }).await })",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"discard_datagram must not hop onto the server runtime",
		);
	});

	function replaceClient(file: string, before: string, after: string) {
		return runPolicy((_fixture, root) => {
			const path = join(root, "crates", "native", "src", "client", file);
			const original = readFileSync(path, "utf8");
			const mutated = original.replace(before, after);
			if (mutated === original) throw new Error(`fixture lacks ${before}`);
			writeFileSync(path, mutated);
		});
	}

	for (const [name, call] of [
		["read_datagram", "state.read_one().await"],
		["read_datagram_batch", "state.read_batch(max).await"],
	] as const) {
		it(`rejects a client runtime hop inside ${name}_inner`, () => {
			const result = replaceClient(
				"session_ops.rs",
				`Ok(${call})`,
				`client_runtime()\n                .spawn(async move { Ok(${call}) }).await?`,
			);
			expect(result.status).toBe(1);
			expect(result.stderr).toContain(
				`client/session_ops.rs: ${name}_inner must not hop onto the client runtime`,
			);
		});

		it(`requires ${name}_inner to use env.spawn_settled directly`, () => {
			const result = replaceClient(
				"session_ops.rs",
				`env.spawn_settled(UNSETTLED, async move { Ok(${call}) })`,
				`other.spawn_settled(UNSETTLED, async move { Ok(${call}) })`,
			);
			expect(result.status).toBe(1);
			expect(result.stderr).toContain(
				`${name}_inner must return env.spawn_settled directly`,
			);
		});

		it(`rejects a redirected ${name} read even inside env.spawn_settled`, () => {
			const result = replaceClient(
				"session_ops.rs",
				call,
				"redirected().await",
			);
			expect(result.status).toBe(1);
			expect(result.stderr).toContain(
				`${name}_inner must await ${call} directly`,
			);
		});
	}

	for (const [name, args] of [
		["read_datagram", "env"],
		["read_datagram_batch", "env, max"],
		["send_datagram", "env, data"],
		["send_datagram_batch", "env, data, elapsed_ms"],
	] as const) {
		it(`rejects bypassing the ${name} client delegate`, () => {
			const result = replaceClient(
				"session_handle.rs",
				`self.${name}_inner(${args})`,
				`self.redirect(${args})`,
			);
			expect(result.status).toBe(1);
			expect(result.stderr).toContain(
				`client/session_handle.rs: ${name} must delegate directly to ${name}_inner`,
			);
		});

		it(`rejects a missing ${name} client delegate`, () => {
			const result = replaceClient(
				"session_ops.rs",
				`fn ${name}_inner(`,
				`fn ${name}_inner_disabled(`,
			);
			expect(result.status).toBe(1);
			expect(result.stderr).toContain(`missing ${name}_inner entry point`);
		});
	}

	it("requires the client no-hop contract in the architecture", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "docs", "ARCHITECTURE.md");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"without `client_runtime().spawn`",
					"using the client runtime",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("must document client datagram delivery");
	});

	it("rejects architecture text that drops the delivery-path contract", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "docs", "ARCHITECTURE.md");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"readDatagram, readDatagramBatch, sendDatagram, and discardDatagram run on the N-API runtime and must not be wrapped in `server_runtime().spawn`.",
					"Datagram methods are dispatched onto the server runtime.",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"must document that readDatagram, readDatagramBatch, sendDatagram, and discardDatagram run on the N-API runtime",
		);
	});

	it("rejects a scheduler worker count derived from the host", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "core", "src", "engine", "runtimes.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					".worker_threads(threads.unwrap_or_else(server_worker_threads))",
					".worker_threads(std::thread::available_parallelism().unwrap().get())",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr, "host scheduler worker detection").toContain(
			"the server runtime must not derive its worker count from the host",
		);
	});

	it("rejects host sizing elsewhere in the runtime builder", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "core", "src", "engine", "runtimes.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					".worker_threads(threads.unwrap_or_else(server_worker_threads))",
					".worker_threads(threads.unwrap_or_else(server_worker_threads))\n    .max_blocking_threads(std::thread::available_parallelism().unwrap().get())",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"the server runtime must not derive its worker count from the host",
		);
	});

	it("rejects a server resolver that derives its unset default from the host", () => {
		const result = runPolicy((_fixture, root) => {
			const path = join(root, "crates", "core", "src", "engine", "runtimes.rs");
			writeFileSync(
				path,
				readFileSync(path, "utf8").replace(
					"return Ok(DEFAULT_SERVER_WORKER_THREADS);",
					"return Ok(std::thread::available_parallelism().unwrap().get());",
				),
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"server_worker_threads() must not derive its worker count from the host",
		);
		expect(result.stderr).toContain(
			"server_worker_threads() must return DEFAULT_SERVER_WORKER_THREADS when the override is unset",
		);
	});

	it("rejects support claims absent from the passing tested matrix", () => {
		const result = runPolicy((fixture) => {
			fixture.support.claimed.push({
				runtime: "deno-2.9.3",
				os: "windows",
				arch: "x64",
			});
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("support table exceeds tested matrix");
	});

	it("rejects optimistic release readiness while any claim remains pending", () => {
		const result = runPolicy((fixture) => {
			fixture.candidate.readiness = "ready";
			getAt(fixture.claims, 1).status = "pending";
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"ready release still has non-passing gaRequired claim wasm-browser",
		);
	});

	it("rejects an unbound zero-known-findings claim in the FAQ", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "docs", "FAQ.md"),
				"The release has zero known P0/P1/P2 defects. See docs/release-status.json.",
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"must not claim zero known P-level findings",
		);
	});

	it("rejects a superseded native-only plan without a historical banner", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "docs", "RELEASE_1.0_HARDENING_PLAN.md"),
				"Native-only release plan. See docs/release-status.json.",
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("must carry an explicit historical banner");
	});

	it("rejects a compatibility matrix presented without candidate-target context", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "docs", "COMPATIBILITY.md"),
				"Supported everywhere. See docs/release-status.json.",
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"must identify themselves as configured release targets",
		);
	});

	it("rejects release documentation that omits enforced blocking gates", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "docs", "RELEASE_CHECKLIST.md"),
				"Required release gates: build only.",
			);
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain("must name the release-blocking fuzz gate");
		expect(result.stderr).toContain(
			"must name the release-blocking package-consumers gate",
		);
	});

	it("rejects a top-level README that drops release-truth readiness deferral", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(join(root, "README.md"), "This surface is stable now.");
		});
		expect(result.status).toBe(1);
		expect(result.stderr).toContain(
			"README.md: release-truth wording must defer support/readiness to docs/release-status.json",
		);
		expect(result.stderr).toContain(
			"README.md: must include the release-truth phrase: Readiness remains pending",
		);
	});

	it("accepts a state-neutral package README", () => {
		const result = runPolicy(() => {});
		expect(result.status, result.stderr).toBe(0);
		expect(result.stderr).not.toContain("packages/webtransport/README.md");
	});

	it("rejects a package README that asserts release status that goes stale", () => {
		const result = runPolicy((_fixture, root) => {
			writeFileSync(
				join(root, "packages", "webtransport", "README.md"),
				[
					"bun add @webtransport-bun/webtransport@canary",
					"No 1.0 release candidate is on npm.",
					"See ../../docs/release-status.json.",
					"This README describes the current candidate surface, not a stable/GA promise.",
				].join("\n"),
			);
		});
		expect(result.status).toBe(1);
		for (const stale of [
			"@canary",
			"no 1.0 release candidate",
			"../../docs/",
			"not a stable/GA promise",
		]) {
			expect(result.stderr).toContain(
				`packages/webtransport/README.md: must not contain release-status wording that goes stale in a published tarball: ${stale}`,
			);
		}
	});
});
