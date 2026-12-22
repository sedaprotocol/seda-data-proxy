/**
 * Runs the TS and Rust images side by side against one set of bench mock venues
 * (same config as performance.bench.ts) and compares response shapes.
 *
 *   NODE_TLS_REJECT_UNAUTHORIZED=0 bun run difftest/bench_compare.ts \
 *     --ts seda-data-proxy:ts-bench --rust seda-data-proxy:rust-bench [--out /tmp/cmp] [--order rust,ts]
 */
import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
	VENUES,
	startMockVenueServer,
} from "../workspace/data-proxy/src/scripts/mock-venue-servers";

const arg = (key: string, fallback: string) => {
	const i = process.argv.indexOf(`--${key}`);
	return i >= 0 ? process.argv[i + 1] : fallback;
};
const images = {
	ts: arg("ts", "seda-data-proxy:ts-bench"),
	rust: arg("rust", "seda-data-proxy:rust-bench"),
};
const outDir = arg("out", "/tmp/sdp-bench-compare");
const order = arg("order", "ts,rust").split(",") as ("ts" | "rust")[];
mkdirSync(outDir, { recursive: true });

const HOST = "host.docker.internal";
const binanceSymbols = Array.from({ length: 40 }, (_, i) => `B${i}USDT`);
const lighterIds = Array.from({ length: 20 }, (_, i) => i + 1);
const dxSymbols = Array.from({ length: 30 }, (_, i) => `DX${i}`);
const pythIds = Array.from({ length: 50 }, (_, i) => i + 1);
const hydroCoins = Array.from({ length: 30 }, (_, i) => `H${i}`);

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const docker = (args: string[]) =>
	spawnSync("docker", args, { encoding: "utf8" });

const mock = await startMockVenueServer(new Set(VENUES));
const origin = `https://${HOST}:${mock.port}`;
const wss = (v: string) => `wss://${HOST}:${mock.port}/${v}`;
const config = {
	routeGroup: "proxy",
	modules: [
		{
			name: "bin",
			type: "binance",
			wsUrl: wss("binance"),
			streamType: "bookTicker",
			subscriptionSymbols: binanceSymbols,
			maxSymbolsPerRequest: 200,
		},
		{
			name: "lig",
			type: "lighter",
			wsUrl: wss("lighter"),
			subscriptionSymbols: lighterIds.map(String),
			maxSymbolsPerRequest: 200,
		},
		{
			name: "dx",
			type: "dxfeed",
			webSocketUrl: wss("dxfeed"),
			acceptAggregationPeriod: 0,
			subscriptions: dxSymbols.map((symbol) => ({ symbol, type: "Quote" })),
			maxFeedsPerRequest: 200,
		},
		{
			name: "pyth",
			type: "pyth-lazer",
			pythLazerApiKeyEnvKey: "PYTH_LAZER_API_KEY",
			streamUrls: [wss("pyth")],
			metadataServiceUrl: origin,
			numConnections: 1,
			priceFeedIds: pythIds.map((id) => ({
				name: `FEED-${id}`,
				id,
				channel: "fixed_rate@200ms",
			})),
			maxFeedsPerRequest: 200,
		},
		{
			name: "hydro",
			type: "hydromancer",
			wsUrl: wss("hydromancer"),
			restBaseUrl: origin,
			hydromancerApiKeyEnvKey: "HYDROMANCER_API_KEY",
			subscriptionCoins: hydroCoins,
			maxCoinsPerRequest: 200,
		},
	],
	routes: [
		{
			type: "binance",
			moduleName: "bin",
			path: "/binance/:symbols",
			method: ["GET"],
			fetchFromModule: "{:symbols}",
		},
		{
			type: "lighter",
			moduleName: "lig",
			path: "/lighter/:markets",
			method: ["GET"],
			fetchFromModule: "{:markets}",
		},
		{
			type: "dxfeed",
			moduleName: "dx",
			path: "/dxfeed/:symbols",
			method: ["GET"],
			fetchFromModule: "{:symbols}",
			eventType: "Quote",
		},
		{
			type: "pyth-lazer",
			moduleName: "pyth",
			path: "/pyth/:ids",
			method: ["GET"],
			fetchFromModule: "{:ids}",
			channel: "fixed_rate@200ms",
		},
		{
			type: "hydromancer",
			moduleName: "hydro",
			path: "/hydromancer/asset-context",
			method: ["POST"],
		},
	],
	multiEndpoint: { enable: true, path: "multi", maxSubRequests: 20 },
};
const workDir = mkdtempSync(join(tmpdir(), "sdp-cmp-"));
const configPath = join(workDir, "config.json");
writeFileSync(configPath, JSON.stringify(config, null, 2));

const multiBody = JSON.stringify({
	binance: { path: `/binance/${binanceSymbols.join(",")}` },
	lighter: { path: `/lighter/${lighterIds.join(",")}` },
	dxfeed: { path: `/dxfeed/${dxSymbols.join(",")}` },
	pyth: { path: `/pyth/${pythIds.join(",")}` },
	hydro: {
		path: "/hydromancer/asset-context",
		method: "POST",
		body: { type: "assetContext", coins: hydroCoins },
	},
	// Edge cases: unknown symbol, unknown route, bad method.
	binanceUnknown: { path: "/binance/NOPEUSDT,B1USDT" },
	lighterUnknown: { path: "/lighter/999" },
	pythUnknown: { path: "/pyth/999" },
	dxUnknown: { path: "/dxfeed/NOPE" },
	notFound: { path: "/nope" },
});

const privateKey = randomBytes(32).toString("hex");
const ports = { ts: 25384, rust: 25385 };
const start = (name: "ts" | "rust") => {
	docker(["rm", "-f", `sdp-cmp-${name}`]);
	const r = docker([
		"run",
		"-d",
		"--name",
		`sdp-cmp-${name}`,
		"--add-host",
		`${HOST}:host-gateway`,
		"-p",
		`127.0.0.1:${ports[name]}:5384`,
		"-v",
		`${configPath}:/app/config.json:ro`,
		"-e",
		`SEDA_DATA_PROXY_PRIVATE_KEY=${privateKey}`,
		"-e",
		"PYTH_LAZER_API_KEY=bench-token",
		"-e",
		"HYDROMANCER_API_KEY=bench-token",
		"-e",
		"NODE_TLS_REJECT_UNAUTHORIZED=0",
		"-e",
		"LOG_LEVEL=Warning",
		images[name],
		"run",
		"--disable-proof",
		"--skip-registration-check",
		"-n",
		"devnet",
		"-c",
		"/app/config.json",
		"-p",
		"5384",
	]);
	if (r.status !== 0) throw new Error(r.stderr);
};

type Shape = string | Shape[] | { [k: string]: Shape };
const shape = (v: unknown): Shape => {
	if (v === null) return "null";
	if (Array.isArray(v)) return v.length === 0 ? [] : [shape(v[0])];
	if (typeof v === "object") {
		const o: Record<string, Shape> = {};
		for (const [k, x] of Object.entries(v as object)) o[k] = shape(x);
		return o;
	}
	return typeof v;
};
const tryJson = (t: string) => {
	try {
		return JSON.parse(t);
	} catch {
		return t;
	}
};
// Sub-results whose body is a JSON string get parsed for comparison.
const deep = (v: unknown): unknown => {
	if (typeof v === "string") {
		const p = tryJson(v);
		return typeof p === "object" && p !== null ? deep(p) : v;
	}
	if (Array.isArray(v)) return v.map(deep);
	if (v && typeof v === "object")
		return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, deep(x)]));
	return v;
};
const keysOrder = (v: unknown): string =>
	JSON.stringify(v, (_k, x) =>
		x && typeof x === "object" && !Array.isArray(x)
			? Object.fromEntries(Object.keys(x).map((k) => [k, x[k]]))
			: x,
	);

const fetchBoth = async (path: string, init?: RequestInit) => {
	const out: Record<
		string,
		{
			status: number;
			headers: Record<string, string>;
			body: unknown;
			text: string;
		}
	> = {};
	for (const name of order) {
		const r = await fetch(`http://127.0.0.1:${ports[name]}${path}`, init);
		const text = await r.text();
		const headers: Record<string, string> = {};
		r.headers.forEach((value, key) => {
			if (
				![
					"date",
					"content-length",
					"connection",
					"keep-alive",
					"transfer-encoding",
				].includes(key)
			)
				headers[key] = value;
		});
		out[name] = { status: r.status, headers, body: deep(tryJson(text)), text };
	}
	return out;
};

let diffs = 0;
const compare = (label: string, a: unknown, b: unknown) => {
	const sa = JSON.stringify(a);
	const sb = JSON.stringify(b);
	if (sa !== sb) {
		diffs++;
		console.log(
			`DIFF ${label}\n  ts:   ${sa.slice(0, 600)}\n  rust: ${sb.slice(0, 600)}`,
		);
	}
};

try {
	start("ts");
	start("rust");
	for (const name of ["ts", "rust"] as const) {
		const deadline = Date.now() + 30_000;
		while (Date.now() < deadline) {
			try {
				if (
					(await fetch(`http://127.0.0.1:${ports[name]}/status`)).status < 500
				)
					break;
			} catch {}
			await sleep(200);
		}
	}
	while (VENUES.some((v) => mock.connected(v) < 2)) await sleep(100);
	mock.startPumps({
		binance: 25,
		lighter: 10,
		dxfeed: 30,
		pyth: 5,
		hydromancer: 1,
	});
	await sleep(3000);

	const cases: [string, string, RequestInit?][] = [
		[
			"multi",
			"/proxy/multi",
			{
				method: "POST",
				headers: { "content-type": "application/json" },
				body: multiBody,
			},
		],
		["binance", `/proxy/binance/${binanceSymbols.slice(0, 3).join(",")}`],
		["lighter", "/proxy/lighter/1,2"],
		["dxfeed", "/proxy/dxfeed/DX0,DX1"],
		["pyth", "/proxy/pyth/1,2"],
		[
			"hydro",
			"/proxy/hydromancer/asset-context",
			{
				method: "POST",
				headers: { "content-type": "application/json" },
				body: JSON.stringify({ type: "assetContext", coins: ["H0", "H1"] }),
			},
		],
		["status-health", "/status/health"],
		["status-info", "/status/info"],
	];
	for (let round = 0; round < 3; round++) {
		for (const [label, path, init] of cases) {
			const r = await fetchBoth(path, init);
			writeFileSync(
				join(outDir, `${label}-${round}.json`),
				JSON.stringify(r, null, 2),
			);
			compare(`${label}#${round} status`, r.ts.status, r.rust.status);
			const unsigned = (h: Record<string, string>) => ({
				...h,
				"x-seda-signature": h["x-seda-signature"] ? "<sig>" : undefined,
			});
			compare(
				`${label}#${round} headers`,
				unsigned(r.ts.headers),
				unsigned(r.rust.headers),
			);
			compare(`${label}#${round} shape`, shape(r.ts.body), shape(r.rust.body));
			compare(
				`${label}#${round} key order`,
				keysOrder(shape(r.ts.body)),
				keysOrder(shape(r.rust.body)),
			);
		}
		await sleep(1000);
	}
	console.log(
		diffs === 0
			? "ALL SHAPES MATCH"
			: `${diffs} differences (responses in ${outDir})`,
	);
	for (const name of ["ts", "rust"] as const) {
		const logs = docker(["logs", "--tail", "2000", `sdp-cmp-${name}`]);
		writeFileSync(join(outDir, `${name}.log`), `${logs.stdout}${logs.stderr}`);
	}
} finally {
	docker(["rm", "-f", "sdp-cmp-ts", "sdp-cmp-rust"]);
	await Promise.race([mock.stop(), sleep(500)]);
	process.exit(diffs === 0 ? 0 : 1);
}
