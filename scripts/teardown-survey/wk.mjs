import { createRequire } from "node:module";
import { parentPort, workerData } from "node:worker_threads";

const require = createRequire(import.meta.url);
const addon = require(process.env.WEBTRANSPORT_NATIVE_ADDON_PATH);
const inflight = new Map();
parentPort.on("message", (m) => {
	if (m.exit) process.exit(0);
});
const dec = (k) => {
	const n = inflight.get(k) - 1;
	if (n) inflight.set(k, n);
	else inflight.delete(k);
};
for (const [name, cls] of Object.entries(addon)) {
	if (typeof cls !== "function" || !cls.prototype) continue;
	for (const m of Object.getOwnPropertyNames(cls.prototype)) {
		if (m === "constructor") continue;
		const d = Object.getOwnPropertyDescriptor(cls.prototype, m);
		if (typeof d.value !== "function") continue;
		const orig = d.value;
		cls.prototype[m] = function (...a) {
			const r = orig.apply(this, a);
			if (r && typeof r.then === "function") {
				const k = `${name}.${m}`;
				inflight.set(k, (inflight.get(k) ?? 0) + 1);
				r.then(
					() => dec(k),
					() => dec(k),
				);
			}
			return r;
		};
	}
}
const { createServer, connect } = await import(
	"../../packages/webtransport/dist/index.js"
);
const { op, port } = workerData;
const ready = (extra = {}) =>
	parentPort.postMessage({
		ready: true,
		inflight: Object.fromEntries(inflight),
		...extra,
	});
const tls = { certPem: "", keyPem: "" };
const big = Buffer.alloc(64 * 1024, 7);

async function sessionOp(session, kind) {
	switch (kind) {
		case "idle":
			return ready();
		case "readDatagram": {
			session
				.incomingDatagrams()
				[Symbol.asyncIterator]()
				.next()
				.catch(() => {});
			return setTimeout(ready, 100);
		}
		case "sendDatagramLoop": {
			let n = 0;
			const tick = () => {
				for (let i = 0; i < 50; i++)
					session.sendDatagram(new Uint8Array(100)).catch(() => {});
				if (++n === 20) ready();
				setImmediate(tick);
			};
			return tick();
		}
		case "sendDatagramBatchLoop": {
			let n = 0;
			const tick = () => {
				session
					.sendDatagramBatch(
						Array.from({ length: 32 }, () => new Uint8Array(100)),
					)
					.catch(() => {});
				if (++n === 200) ready();
				setImmediate(tick);
			};
			return tick();
		}
		case "acceptBidi": {
			const s = session.incomingBidirectionalStreams;
			if (typeof s === "function")
				s.call(session)
					[Symbol.asyncIterator]()
					.next()
					.catch(() => {});
			else
				s.getReader()
					.read()
					.catch(() => {});
			return setTimeout(ready, 100);
		}
		case "acceptUni": {
			const s = session.incomingUnidirectionalStreams;
			if (typeof s === "function")
				s.call(session)
					[Symbol.asyncIterator]()
					.next()
					.catch(() => {});
			else
				s.getReader()
					.read()
					.catch(() => {});
			return setTimeout(ready, 100);
		}
		case "bidiRead": {
			const d = await session.createBidirectionalStream();
			d.on("error", () => {});
			d.write(Buffer.from("hi"));
			d.on("data", () => {});
			globalThis.keep = d;
			return setTimeout(ready, 200);
		}
		case "bidiWritePending": {
			const d = await session.createBidirectionalStream();
			d.on("error", () => {});
			globalThis.keep = d;
			let i = 0;
			while (d.write(big) && i < 2000) i++;
			return setTimeout(ready, 300);
		}
		case "uniWritePending": {
			const w = await session.createUnidirectionalStream();
			w.on("error", () => {});
			globalThis.keep = w;
			let i = 0;
			while (w.write(big) && i < 2000) i++;
			return setTimeout(ready, 300);
		}
		case "createBidiLoop": {
			let n = 0;
			const tick = () => {
				for (let i = 0; i < 10; i++)
					session.createBidirectionalStream().then(
						(d) => {
							d.on("error", () => {});
							d.end(Buffer.from("x"));
						},
						() => {},
					);
				if (++n === 30) ready();
				setImmediate(tick);
			};
			return tick();
		}
		case "createBidiLoopNoBuf": {
			let n = 0;
			const tick = () => {
				for (let i = 0; i < 10; i++)
					session.createBidirectionalStream().then(
						(d) => {
							d.on("error", () => {});
							d.end();
						},
						() => {},
					);
				if (++n === 30) ready();
				setImmediate(tick);
			};
			return tick();
		}
		case "writeLoop": {
			const d = await session.createBidirectionalStream();
			d.on("error", () => {});
			d.on("data", () => {});
			let n = 0;
			const tick = () => {
				for (let i = 0; i < 20; i++) d.write(Buffer.from("hello"));
				if (++n === 200) ready();
				setImmediate(tick);
			};
			return tick();
		}
		case "bidiReadNoBuf": {
			const d = await session.createBidirectionalStream();
			d.on("error", () => {});
			d.on("data", () => {});
			globalThis.keep = d;
			return setTimeout(ready, 200);
		}
		case "bidiWriteFlood": {
			const d = await session.createBidirectionalStream();
			d.on("error", () => {});
			globalThis.keep = d;
			for (let i = 0; i < 600; i++) d.write(big);
			return setTimeout(ready, 500);
		}
		case "incomingBidiRead": {
			parentPort.postMessage({ wantPeerBidi: true });
			const s = session.incomingBidirectionalStreams;
			const it =
				typeof s === "function"
					? s.call(session)[Symbol.asyncIterator]()
					: s.getReader();
			const r = await (it.next ? it.next() : it.read());
			const st = r.value;
			if (typeof st.on === "function") {
				st.on("error", () => {});
				st.on("data", () => {});
			} else {
				st.readable
					.getReader()
					.read()
					.then(
						() => {},
						() => {},
					);
			}
			globalThis.keep = st;
			return setTimeout(ready, 300);
		}
		case "draining": {
			session.draining.catch(() => {});
			return setTimeout(ready, 100);
		}
		case "discardDatagram": {
			session.discardIncomingDatagram(60000).catch?.(() => {});
			return setTimeout(ready, 100);
		}
		case "closeThenIdle": {
			session.close({ code: 7, reason: "bye" });
			await session.closed.catch(() => {});
			return setTimeout(ready, 300);
		}
		case "createBidiWait": {
			const opens = [];
			for (let i = 0; i < 400; i++)
				opens.push(
					session.createBidirectionalStream({ waitUntilAvailable: true }).then(
						(d) => {
							d.on("error", () => {});
							return d;
						},
						() => {},
					),
				);
			globalThis.keep = opens;
			return setTimeout(ready, 500);
		}
		case "finishLoop": {
			let n = 0;
			const tick = () => {
				session.createUnidirectionalStream().then(
					(w) => {
						w.on("error", () => {});
						w.end(Buffer.from("x"));
					},
					() => {},
				);
				if (++n === 100) ready();
				setImmediate(tick);
			};
			return tick();
		}
		default:
			throw new Error(`unknown op ${kind}`);
	}
}

const [side, kind] = op.split(".");
if (side === "s") {
	const server = createServer({
		host: "127.0.0.1",
		port: 0,
		tls,
		...(kind.startsWith("closeLog") ? { log: () => {}, debug: true } : {}),
		onSession: (session) => {
			if (kind === "closeLogSess") {
				globalThis.sess = session;
				server.close().catch(() => {});
				return ready();
			}
			globalThis.sess = session;
			sessionOp(session, kind).catch((e) =>
				parentPort.postMessage({ error: String(e) }),
			);
		},
	});
	globalThis.server = server;
	if (kind === "tlsLoop") {
		let n = 0;
		const tick = () => {
			for (let i = 0; i < 4; i++)
				server
					.setUnknownSniPolicy(i % 2 ? "reject" : "default")
					.catch(() => {});
			server.updateTls({}).catch(() => {});
			if (++n === 100) ready();
			setImmediate(tick);
		};
		tick();
	} else if (kind === "close" || kind === "closeLog") {
		server.close().catch(() => {});
		ready();
	} else parentPort.postMessage({ port: server.address.port });
} else {
	if (kind === "connectBlackhole") {
		connect(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		}).catch(() => {});
		setTimeout(ready, 300);
	} else {
		const session = await connect(`https://127.0.0.1:${port}`, {
			tls: { insecureSkipVerify: true },
		});
		globalThis.sess = session;
		await sessionOp(session, kind);
	}
}
