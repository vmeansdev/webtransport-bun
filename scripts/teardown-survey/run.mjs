import dgram from "node:dgram";
import { Worker } from "node:worker_threads";

const { createServer, connect } = await import(
	"../../packages/webtransport/dist/index.js"
);
const op = process.argv[2];
const [side, kind] = op.split(".");
const tls = { certPem: "", keyPem: "" };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let parentServer, parentSession, black;
let workerPort;
if (side === "c") {
	if (kind === "connectBlackhole") {
		black = dgram.createSocket("udp4");
		await new Promise((r) => black.bind(0, "127.0.0.1", r));
		workerPort = black.address().port;
	} else {
		parentServer = createServer({
			host: "127.0.0.1",
			port: 0,
			tls,
			onSession: (s) => {
				parentSession = s;
				s.closed.then(
					(i) => console.log("PEER-CLOSED", JSON.stringify(i)),
					(e) => console.log("PEER-CLOSED-ERR", String(e)),
				);
			},
		});
		workerPort = parentServer.address.port;
	}
}
let expectedExit = false;
const w = new Worker(new URL("./wk.mjs", import.meta.url), {
	workerData: { op, port: workerPort },
});
const t0 = Date.now();
const done = new Promise((resolve, reject) => {
	w.on("error", (e) => reject(e));
	w.on("exit", (c) => {
		if (!expectedExit || c !== (process.env.WORKEREXIT ? 0 : 1))
			reject(new Error(`unexpected worker exit ${c}`));
		console.log("WORKER-EXIT", c, Date.now() - t0);
	});
	w.on("message", async (m) => {
		if (m.error) {
			return reject(new Error(m.error));
		}
		if (m.port) {
			parentSession = await connect(`https://127.0.0.1:${m.port}`, {
				tls: { insecureSkipVerify: true },
			});
			parentSession.closed.catch(() => {});
		}
		if (m.wantPeerBidi) {
			while (!parentSession) await sleep(10);
			const sess = parentSession;
			const d = await sess.createBidirectionalStream();
			d.on("error", () => {});
			d.write(Buffer.from("first"));
			globalThis.peerKeep = d;
		}
		if (m.ready) {
			console.log("INFLIGHT", JSON.stringify(m.inflight));
			if (process.env.WORKEREXIT) {
				expectedExit = true;
				const ex = new Promise((r) => w.once("exit", r));
				w.postMessage({ exit: true });
				await ex;
				console.log("WORKER-SELF-EXITED");
				resolve();
				return;
			}
			if (process.env.NOTERM) {
				await sleep(3000);
				console.log("NOTERM-SURVIVED");
				process.exit(0);
			}
			expectedExit = true;
			await w.terminate();
			resolve();
		}
	});
});
const to = setTimeout(() => {
	console.log("TIMEOUT waiting for ready");
	process.exit(3);
}, 15000);
await done;
clearTimeout(to);
console.log("TERMINATED after", Date.now() - t0, "ms");
await sleep(3000);
console.log("SURVIVED");
process.exit(0);
