import { describe, expect, test } from "bun:test";
import { ManagerLogger } from "../src/backend/manager-logger.js";
import { sessionConnectionStats } from "../src/backend/session-stats.js";
import type { ConnStatsSnapshot } from "../src/wasm/endpoint-helpers.js";

const ZERO_STATS = {
	bytesSent: 0,
	bytesReceived: 0,
	packetsSent: 0,
	packetsReceived: 0,
	datagrams: {
		droppedIncoming: 0,
		expiredIncoming: 0,
		expiredOutgoing: 0,
		lostOutgoing: 0,
	},
};

function snapshot(
	overrides: Partial<ConnStatsSnapshot> = {},
): ConnStatsSnapshot {
	return {
		bytesSent: 10,
		bytesReceived: 20,
		packetsSent: 3,
		packetsReceived: 4,
		datagrams: {
			droppedIncoming: 1,
			expiredIncoming: 2,
			expiredOutgoing: 3,
			lostOutgoing: 4,
		},
		smoothedRttMs: 12,
		...overrides,
	};
}

describe("sessionConnectionStats", () => {
	test("returns zeroed stats when no snapshot is available", () => {
		expect(sessionConnectionStats(null)).toEqual(ZERO_STATS);
	});

	test("returns zeroed stats when the snapshot carries an error", () => {
		expect(sessionConnectionStats(snapshot({ error: "gone" }))).toEqual(
			ZERO_STATS,
		);
	});

	test("passes the counters and datagram stats through for a healthy snapshot", () => {
		const snap = snapshot();
		const out = sessionConnectionStats(snap);
		expect(out).toEqual({
			bytesSent: 10,
			bytesReceived: 20,
			packetsSent: 3,
			packetsReceived: 4,
			datagrams: snap.datagrams,
		});
		expect("smoothedRttMs" in out).toBe(false);
	});
});

describe("ManagerLogger", () => {
	test("emit before set is a no-op", () => {
		expect(() => new ManagerLogger().emit("x", { a: 1 })).not.toThrow();
	});

	test("redacts PEM fields unless debug is on", () => {
		const events: unknown[] = [];
		const logger = new ManagerLogger();
		logger.set((e) => events.push(e), false);
		logger.emit("tls", {
			certPem: "c",
			KEYPEM: "k",
			defaultCertHashBase64: "h",
			n: 1,
		});
		expect(events).toEqual([{ type: "tls", defaultCertHashBase64: "h", n: 1 }]);
	});

	test("delivers PEM fields in debug mode", () => {
		const events: unknown[] = [];
		const logger = new ManagerLogger();
		logger.set((e) => events.push(e), true);
		logger.emit("tls", { certPem: "c", KEYPEM: "k" });
		expect(events).toEqual([{ type: "tls", certPem: "c", KEYPEM: "k" }]);
	});

	test("a throwing logger does not propagate", () => {
		const logger = new ManagerLogger();
		logger.set(() => {
			throw new Error("boom");
		}, false);
		expect(() => logger.emit("x", {})).not.toThrow();
	});

	test("set(null) stops delivery", () => {
		const events: unknown[] = [];
		const logger = new ManagerLogger();
		logger.set((e) => events.push(e), false);
		logger.emit("a", {});
		logger.set(null, false);
		logger.emit("b", {});
		expect(events).toEqual([{ type: "a" }]);
	});
});
