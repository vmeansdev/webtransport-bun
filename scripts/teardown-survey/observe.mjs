import { createServer } from "../../packages/webtransport/dist/index.js";

const server = createServer({
	host: "127.0.0.1",
	port: 0,
	tls: JSON.parse(process.env.WT_SURVEY_TLS),
	onSession: () => {},
});
for (let i = 0; i < 100; i++)
	await server.setUnknownSniPolicy(i % 2 ? "default" : "reject");
await server.close();
// Give the host a turn to finalize released functions. Require natural exit.
await new Promise((resolve) => setTimeout(resolve, 1000));
console.log("CLOSED 100");
