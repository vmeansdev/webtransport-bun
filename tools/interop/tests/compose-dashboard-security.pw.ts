import { expect, test } from "@playwright/test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const dashboard = readFileSync(
	resolve(
		import.meta.dirname,
		"../../../examples/compose-collab/public/index.html",
	),
	"utf8",
);

test("renders peer-controlled dashboard data as inert text", async ({
	page,
}) => {
	const payload = {
		now: "2026-07-31T00:00:00.000Z",
		activeSessions: 1,
		sessions: [
			{
				id: '<img src="/missing" onerror="window.xssExecuted=true">',
				peer: '<svg onload="window.xssExecuted=true">peer</svg>',
			},
		],
		counters: { datagramIn: 1 },
		recentEvents: [
			{
				at: "<script>window.xssExecuted=true</script>",
				type: "<b>event</b>",
				detail: { body: '<img src=x onerror="window.xssExecuted=true">' },
			},
		],
	};
	await page.addInitScript(() => {
		(window as unknown as { xssExecuted?: boolean }).xssExecuted = false;
	});
	await page.route("http://dashboard.test/state", (route) =>
		route.fulfill({
			status: 200,
			contentType: "application/json",
			body: JSON.stringify(payload),
		}),
	);

	await page.route("http://dashboard.test/", (route) =>
		route.fulfill({ contentType: "text/html", body: dashboard }),
	);
	await page.goto("http://dashboard.test/");
	const [session] = payload.sessions;
	const [event] = payload.recentEvents;
	await expect(page.locator("#sessions code")).toHaveText([
		session!.id,
		session!.peer,
	]);
	await expect(page.locator("#events code")).toHaveText([
		event!.at,
		event!.type,
		JSON.stringify(event!.detail),
	]);
	// Absence of live nodes checks delayed handlers too. A flag that starts
	// false can otherwise satisfy a negative poll before the handler fires.
	const safety = await page.evaluate(() => ({
		forbidden: document.querySelectorAll(
			":is(#sessions, #events) :is(img, svg, script, b, [onload], [onerror])",
		).length,
		executed: (window as unknown as { xssExecuted: boolean }).xssExecuted,
	}));
	expect(safety).toEqual({ forbidden: 0, executed: false });
});
