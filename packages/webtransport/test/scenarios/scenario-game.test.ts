import { describe, expect, it } from "bun:test";
import { runGameClients } from "../../../../examples/scenarios/game/client.js";
import { startGameServer } from "../../../../examples/scenarios/game/server.js";
import { generateDevTls } from "../../../../examples/scenarios/shared/dev-tls.js";
import { runChild } from "../helpers/child.js";

// Keeps docs/scenarios/realtime-games.md's example runnable. It checks that
// the example works end to end at a small scale, not how fast it is: the
// runbook's numbers come from dedicated hardware, not from this test.
describe("scenario example: realtime game", () => {
	it("joins a fleet, acks at least 90% of actions and delivers snapshots", async () => {
		const tls = generateDevTls();
		const game = startGameServer({
			port: 0,
			host: "127.0.0.1",
			tls,
			rateLimits: { handshakesPerSec: 1000, handshakesBurst: 1000 },
		});
		try {
			const report = await runGameClients({
				url: `https://127.0.0.1:${game.port}/realm`,
				caPem: tls.caPem,
				players: 20,
				durationMs: 2500,
			});
			expect(report.connectFailures).toBe(0);
			expect(report.players).toBe(20);
			expect(report.actionsSent).toBeGreaterThan(0);
			// Allow a small amount of datagram loss during this smoke run.
			expect(report.acksReceived).toBeGreaterThanOrEqual(
				report.actionsSent * 0.9,
			);
			expect(report.snapshotDelivery).toBeGreaterThan(0.5);
			expect(game.snapshotErrors).toBe(0);
		} finally {
			await game.close();
		}
	}, 30_000);
});

// Timer instrumentation and the stub transport live only in the bounded child.
for (const durationMs of [1, 850]) {
	it(`stops phased senders after a ${durationMs} ms run`, async () => {
		const child = await runChild(
			`
      import { mock } from "bun:test";
      const startup = new Set();
      const periods = new Set();
      const start = globalThis.setTimeout, repeat = globalThis.setInterval;
      const stop = globalThis.clearTimeout, cancel = globalThis.clearInterval;
      let sent = 0, closed = 0, afterReturn = 0, returned = false;
      mock.module(PUBLIC_MODULE, () => ({
         connect: async () => ({
            incomingDatagrams: () => [],
            async sendDatagram() { sent++; if(returned) afterReturn++; },
            close() { closed++; },
         }),
      }));
      const { runGameClients } = await import(${JSON.stringify(new URL("../../../../examples/scenarios/game/client.ts", import.meta.url).href)});
      Math.random=()=>0.9;
      globalThis.setTimeout=(fn,ms,...args)=>{
         if(ms!==225)return start(fn,ms,...args);
         const handle=start(()=>{startup.delete(handle);fn(...args)},ms);
         startup.add(handle);
         return handle;
      };
      globalThis.clearTimeout=(id)=>{startup.delete(id);stop(id);};
      globalThis.setInterval=(fn,ms,...args)=>{
         const handle=repeat(fn,ms,...args);
         if(ms===250) periods.add(handle);
         return handle;
      };
      globalThis.clearInterval=(id)=>{periods.delete(id);cancel(id);};
      try{
         const result=await runGameClients({players:1,durationMs:${durationMs},url:"https://localhost/",caPem:""});
         returned=true;
         const outstanding=startup.size+periods.size;
         await Bun.sleep(550);
         report({players:result.players, closed, active:sent>0, outstanding, afterReturn});
      }finally{
         for(const handle of startup)stop(handle);
         for(const handle of periods)cancel(handle);
      }
    `,
			{},
			8000,
		);
		expect(child.exitCode, child.stderr).toBe(0);
		expect(child.result).toEqual({
			players: 1,
			closed: 1,
			active: durationMs > 250,
			outstanding: 0,
			afterReturn: 0,
		});
	}, 10000);
}
