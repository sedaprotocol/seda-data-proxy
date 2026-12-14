import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import {
	Clock,
	Duration,
	Effect,
	Fiber,
	LogLevel,
	Logger,
	Schedule,
	TestClock,
	TestContext,
} from "effect";
import { SocketHealthRegistry } from "../../services/socket-health";
import {
	FakeWebSocket,
	installFakeWebSocket,
} from "./fake-websocket.test-helpers";
import { createPriceCache } from "./price-cache";
import { createVenueWS, makeSendGate } from "./venue-ws";

const flush = () => new Promise<void>((r) => setTimeout(r, 0));

const waitForSocket = async (index: number): Promise<FakeWebSocket> => {
	for (let attempt = 0; attempt < 200; attempt++) {
		const ws = FakeWebSocket.instances[index];
		if (ws?.hasListener("open")) return ws;
		await new Promise<void>((r) => setTimeout(r, 5));
	}
	throw new Error(`WebSocket #${index} was never created and listened to`);
};

const parseControl = (raw: string) =>
	JSON.parse(raw) as { op: string; keys: string[] };

let restoreWebSocket: (() => void) | undefined;

beforeEach(() => {
	restoreWebSocket = installFakeWebSocket();
});

afterEach(() => {
	restoreWebSocket?.();
});

const startClient = (options?: {
	keepaliveInterval?: Duration.Duration;
	maxMessages?: number;
	maxMessagesWindow?: Duration.Duration;
	maxBurst?: number;
	maxBurstWindow?: Duration.Duration;
	reconnectSchedule?: Schedule.Schedule<unknown, unknown, never>;
	preSubscribed?: string[];
	health?: SocketHealthRegistry;
	seed?: {
		start: (keys: string[]) => Effect.Effect<void, never, never>;
		stop: (keys: string[]) => Effect.Effect<void, never, never>;
		restart: (keys: string[]) => Effect.Effect<void, never, never>;
	};
	parseInboundFrame?: (raw: string) => {
		kind: "tickers";
		frames: Array<{
			key: string;
			frame: Record<string, unknown>;
			action?: "write" | "ignore" | "resubscribe" | "reseed";
		}>;
	} | null;
}) =>
	Effect.gen(function* () {
		const cache = yield* createPriceCache<string, Record<string, unknown>>();
		const ws = yield* createVenueWS({
			venue: "venue",
			config: {
				name: "venue-test",
				wsUrl: "wss://example.test/ws",
				maxMessages: options?.maxMessages ?? 5,
				maxMessagesWindow: options?.maxMessagesWindow ?? Duration.seconds(1),
				maxBurst: options?.maxBurst,
				maxBurstWindow: options?.maxBurstWindow,
				reconnectMaxBackoff: Duration.seconds(30),
				reconnectStableThreshold: Duration.seconds(30),
			},
			cache,
			health: options?.health ?? new SocketHealthRegistry(),
			reconnectSchedule:
				options?.reconnectSchedule ?? Schedule.spaced(Duration.minutes(10)),
			keepalive:
				options?.keepaliveInterval === undefined
					? undefined
					: {
							interval: options.keepaliveInterval,
							pingFrame: "ping",
						},
			buildSubscribeFrame: (keys) => JSON.stringify({ op: "subscribe", keys }),
			buildUnsubscribeFrame: (keys) =>
				JSON.stringify({ op: "unsubscribe", keys }),
			seed: options?.seed,
			parseInboundFrame:
				options?.parseInboundFrame ??
				((raw) => {
					let json: unknown;
					try {
						json = JSON.parse(raw);
					} catch {
						return null;
					}
					if (typeof json !== "object" || json === null) return null;
					const record = json as Record<string, unknown>;
					if (typeof record.s !== "string") return null;
					return {
						kind: "tickers" as const,
						frames: [{ key: record.s, frame: record }],
					};
				}),
		});
		if (options?.preSubscribed !== undefined) {
			yield* ws.subscribe(options.preSubscribed);
		}
		const fiber = yield* ws.start();
		return { cache, ws, fiber };
	}).pipe(Logger.withMinimumLogLevel(LogLevel.None));

describe("createVenueWS", () => {
	it("opens the WS at the configured url and batches the subscribe on open", async () => {
		const { fiber, ws: service } = await Effect.runPromise(
			startClient({ preSubscribed: ["BTC", "ETH"] }),
		);
		await flush();

		expect(FakeWebSocket.instances.length).toBe(1);
		const ws = FakeWebSocket.instances[0];
		expect(ws.url).toBe("wss://example.test/ws");

		ws.triggerOpen();
		await flush();

		expect(ws.sent.length).toBe(1);
		expect(parseControl(ws.sent[0])).toEqual({
			op: "subscribe",
			keys: ["BTC", "ETH"],
		});
		expect(await Effect.runPromise(service.hasError())).toBe(false);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("writes inbound frames for desired keys into the cache", async () => {
		const { cache, fiber } = await Effect.runPromise(
			startClient({ preSubscribed: ["BTC"] }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		const frame = { s: "BTC", px: "67123.44" };
		ws.triggerMessage(JSON.stringify(frame));
		await flush();

		expect(await Effect.runPromise(cache.getOrWaitPrice("BTC"))).toEqual(frame);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("drops inbound frames for keys not in the desired set", async () => {
		const { cache, fiber } = await Effect.runPromise(
			startClient({ preSubscribed: ["BTC"] }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		ws.triggerMessage(JSON.stringify({ s: "ETH", px: "3500.10" }));
		await flush();

		expect(cache.size()).toBe(0);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("marks hasError after the socket closes", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({ preSubscribed: ["BTC"] }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();
		expect(await Effect.runPromise(service.hasError())).toBe(false);

		ws.triggerClose();
		await flush();

		expect(await Effect.runPromise(service.hasError())).toBe(true);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("reports a socket to health only after it stays down for the grace", async () => {
		const registry = new SocketHealthRegistry();
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: ["BTC"],
				reconnectSchedule: Schedule.spaced(Duration.millis(10)),
				health: registry,
			}),
		);
		await flush();
		const ws1 = FakeWebSocket.instances[0];
		ws1.triggerOpen();
		await flush();

		// An error flips the REST-fallback flag immediately, without starting the grace.
		ws1.triggerError();
		await flush();
		expect(await Effect.runPromise(service.hasError())).toBe(true);
		expect(registry.staleSockets(Date.now() + 60_000)).toEqual([]);

		ws1.triggerClose();
		await flush();
		expect(registry.staleSockets(Date.now() + 60_000)).toEqual([
			{
				module: "venue-test",
				venue: "venue",
				disconnectedForMs: expect.any(Number),
			},
		]);

		const ws2 = await waitForSocket(1);
		ws2.triggerOpen();
		await flush();
		expect(registry.staleSockets(Date.now() + 60_000)).toEqual([]);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("ignores non-json frames and payloads with no key", async () => {
		const { cache, fiber } = await Effect.runPromise(
			startClient({ preSubscribed: ["BTC"] }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		ws.triggerMessage(JSON.stringify({ result: null, id: 1 }));
		ws.triggerMessage("not json");
		await flush();

		expect(cache.size()).toBe(0);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("subscribe is idempotent: a duplicate key sends no extra frame", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({ preSubscribed: ["BTC"] }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();
		expect(ws.sent.length).toBe(1);

		await Effect.runPromise(service.subscribe(["BTC"]));
		await Effect.runPromise(service.subscribe(["BTC"]));
		await flush();

		expect(ws.sent.length).toBe(1);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("enqueues one frame per key when the builder returns an array", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			Effect.gen(function* () {
				const cache = yield* createPriceCache<
					string,
					Record<string, unknown>
				>();
				const ws = yield* createVenueWS({
					venue: "venue",
					config: {
						name: "venue-test",
						wsUrl: "wss://example.test/ws",
						maxMessages: 5,
						maxMessagesWindow: Duration.seconds(1),
						reconnectMaxBackoff: Duration.seconds(30),
						reconnectStableThreshold: Duration.seconds(30),
					},
					cache,
					health: new SocketHealthRegistry(),
					reconnectSchedule: Schedule.spaced(Duration.minutes(10)),
					buildSubscribeFrame: (keys) =>
						keys.map((key) => JSON.stringify({ op: "subscribe", keys: [key] })),
					buildUnsubscribeFrame: (keys) =>
						keys.map((key) =>
							JSON.stringify({ op: "unsubscribe", keys: [key] }),
						),
					parseInboundFrame: () => null,
				});
				const fiber = yield* ws.start();
				return { ws, fiber };
			}).pipe(Logger.withMinimumLogLevel(LogLevel.None)),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		await Effect.runPromise(service.subscribe(["BTC", "ETH"]));
		await flush();

		expect(ws.sent.map(parseControl)).toEqual([
			{ op: "subscribe", keys: ["BTC"] },
			{ op: "subscribe", keys: ["ETH"] },
		]);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("replies to an inbound ping immediately when pongFrame is configured", async () => {
		const { fiber } = await Effect.runPromise(
			Effect.gen(function* () {
				const cache = yield* createPriceCache<
					string,
					Record<string, unknown>
				>();
				const ws = yield* createVenueWS({
					venue: "venue",
					config: {
						name: "venue-test",
						wsUrl: "wss://example.test/ws",
						maxMessages: 5,
						maxMessagesWindow: Duration.seconds(1),
						reconnectMaxBackoff: Duration.seconds(30),
						reconnectStableThreshold: Duration.seconds(30),
					},
					cache,
					health: new SocketHealthRegistry(),
					reconnectSchedule: Schedule.spaced(Duration.minutes(10)),
					keepalive: {
						interval: Duration.minutes(10),
						pingFrame: "ping",
						pongFrame: "pong",
					},
					buildSubscribeFrame: (keys) =>
						JSON.stringify({ op: "subscribe", keys }),
					buildUnsubscribeFrame: (keys) =>
						JSON.stringify({ op: "unsubscribe", keys }),
					parseInboundFrame: (raw) => {
						if (raw === "ping") return { kind: "ping" };
						return null;
					},
				});
				yield* ws.subscribe(["BTC"]);
				const fiber = yield* ws.start();
				return { fiber };
			}).pipe(Logger.withMinimumLogLevel(LogLevel.None)),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();
		ws.sent.length = 0;

		ws.triggerMessage("ping");
		await flush();

		expect(ws.sent).toEqual(["pong"]);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("subscribe batches multiple new keys into one frame", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({ preSubscribed: [] }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();
		expect(ws.sent.length).toBe(0);

		await Effect.runPromise(service.subscribe(["BTC", "ETH", "SOL"]));
		await flush();

		expect(ws.sent.length).toBe(1);
		expect(parseControl(ws.sent[0])).toEqual({
			op: "subscribe",
			keys: ["BTC", "ETH", "SOL"],
		});

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("unsubscribe removes the key and sends an unsubscribe frame", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({ preSubscribed: ["BTC"] }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();
		expect(ws.sent.length).toBe(1);

		await Effect.runPromise(service.unsubscribe(["ETH"]));
		await flush();
		expect(ws.sent.length).toBe(1);

		await Effect.runPromise(service.unsubscribe(["BTC"]));
		await flush();
		expect(ws.sent.length).toBe(2);
		expect(parseControl(ws.sent[1])).toEqual({
			op: "unsubscribe",
			keys: ["BTC"],
		});

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("reconnects after a close, producing a second WebSocket instance", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: ["BTC"],
				reconnectSchedule: Schedule.spaced(Duration.millis(10)),
			}),
		);
		await flush();

		expect(FakeWebSocket.instances.length).toBe(1);
		const ws1 = FakeWebSocket.instances[0];
		ws1.triggerOpen();
		await flush();

		ws1.triggerClose();
		const ws2 = await waitForSocket(1);
		expect(ws2).not.toBe(ws1);

		ws2.triggerOpen();
		await flush();
		expect(await Effect.runPromise(service.hasError())).toBe(false);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("resubscribes desired keys after reconnect", async () => {
		const { fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: ["BTC", "ETH"],
				reconnectSchedule: Schedule.spaced(Duration.millis(10)),
			}),
		);
		await flush();

		const ws1 = FakeWebSocket.instances[0];
		ws1.triggerOpen();
		await flush();
		expect(parseControl(ws1.sent[0])).toEqual({
			op: "subscribe",
			keys: ["BTC", "ETH"],
		});

		ws1.triggerClose();
		const ws2 = await waitForSocket(1);
		ws2.triggerOpen();
		await flush();
		expect(parseControl(ws2.sent[0])).toEqual({
			op: "subscribe",
			keys: ["BTC", "ETH"],
		});

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("recovers from a send error by closing the socket and reconnecting", async () => {
		FakeWebSocket.sendImpl = (instance, data) => {
			if (FakeWebSocket.instances.indexOf(instance) === 0) {
				throw new Error("send-blew-up");
			}
			instance.sent.push(data);
		};

		const { ws: service, fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: ["BTC"],
				reconnectSchedule: Schedule.spaced(Duration.millis(10)),
			}),
		);
		await flush();

		const ws1 = FakeWebSocket.instances[0];
		ws1.triggerOpen();
		await flush();

		const ws2 = await waitForSocket(1);
		ws2.triggerOpen();
		await flush();

		expect(parseControl(ws2.sent[0])).toEqual({
			op: "subscribe",
			keys: ["BTC"],
		});
		expect(await Effect.runPromise(service.hasError())).toBe(false);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("paces outbound frames to stay under maxMessages per maxMessagesWindow", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: [],
				maxMessages: 2,
				maxMessagesWindow: Duration.millis(80),
			}),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		await Effect.runPromise(service.subscribe(["BTC"]));
		await Effect.runPromise(service.subscribe(["ETH"]));
		await Effect.runPromise(service.subscribe(["SOL"]));
		await Effect.runPromise(service.subscribe(["DOGE"]));
		await Effect.runPromise(service.subscribe(["XRP"]));
		await flush();

		expect(ws.sent.length).toBe(2);
		await new Promise<void>((r) => setTimeout(r, 40));
		expect(ws.sent.length).toBe(2);

		await new Promise<void>((r) => setTimeout(r, 80));
		expect(ws.sent.length).toBe(4);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("caps bursts and keeps queue order", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: [],
				maxMessages: 10,
				maxMessagesWindow: Duration.seconds(1),
				maxBurst: 2,
				maxBurstWindow: Duration.millis(60),
			}),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		for (const key of ["BTC", "ETH", "SOL", "DOGE", "XRP"]) {
			await Effect.runPromise(service.subscribe([key]));
		}
		await flush();
		expect(ws.sent.length).toBe(2);

		await new Promise<void>((r) => setTimeout(r, 90));
		expect(ws.sent.length).toBe(4);

		await new Promise<void>((r) => setTimeout(r, 60));
		expect(ws.sent.map((raw) => parseControl(raw).keys[0])).toEqual([
			"BTC",
			"ETH",
			"SOL",
			"DOGE",
			"XRP",
		]);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("keeps the message budget across a reconnect", async () => {
		const { ws: service, fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: [],
				maxMessages: 2,
				maxMessagesWindow: Duration.millis(150),
				reconnectSchedule: Schedule.spaced(Duration.millis(1)),
			}),
		);
		await flush();
		const first = FakeWebSocket.instances[0];
		first.triggerOpen();
		await flush();
		await Effect.runPromise(service.subscribe(["BTC"]));
		await Effect.runPromise(service.subscribe(["ETH"]));
		await flush();
		expect(first.sent.length).toBe(2);

		first.triggerClose(1012, "server shutting down");
		const second = await waitForSocket(1);
		second.triggerOpen();
		await flush();
		// The venue still counts the two frames sent on the first socket.
		expect(second.sent).toEqual([]);

		await new Promise<void>((r) => setTimeout(r, 200));
		expect(second.sent.map(parseControl)).toEqual([
			{ op: "subscribe", keys: ["BTC", "ETH"] },
		]);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("sends keepalive out of band when configured", async () => {
		const { fiber } = await Effect.runPromise(
			startClient({ keepaliveInterval: Duration.millis(30) }),
		);
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		await new Promise<void>((r) => setTimeout(r, 80));
		expect(ws.sent.some((raw) => raw === "ping")).toBe(true);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("seeds new keys, reseeds without a socket frame, and reseeds on reconnect", async () => {
		const calls: string[] = [];
		const note =
			(label: string) =>
			(keys: string[]): Effect.Effect<void, never, never> =>
				Effect.sync(() => {
					calls.push(`${label}:${keys.join(",")}`);
				});
		const { cache, fiber } = await Effect.runPromise(
			startClient({
				preSubscribed: ["BTC"],
				reconnectSchedule: Schedule.spaced(Duration.millis(10)),
				seed: {
					start: note("start"),
					stop: note("stop"),
					restart: note("restart"),
				},
				parseInboundFrame: () => ({
					kind: "tickers",
					frames: [
						{
							key: "BTC",
							frame: { s: "BTC" },
							action: "reseed",
						},
					],
				}),
			}),
		);
		await flush();
		const ws1 = FakeWebSocket.instances[0];
		ws1.triggerOpen();
		await flush();

		expect(calls).toEqual(["start:BTC"]);
		expect(ws1.sent.length).toBe(1);

		ws1.triggerMessage(JSON.stringify({ s: "BTC" }));
		await flush();
		expect(calls).toEqual(["start:BTC", "restart:BTC"]);
		expect(cache.size()).toBe(0);
		expect(ws1.sent.length).toBe(1);

		ws1.triggerClose();
		await flush();
		expect(calls).toEqual(["start:BTC", "restart:BTC", "stop:BTC"]);

		const ws2 = await waitForSocket(1);
		ws2.triggerOpen();
		await flush();
		expect(calls).toEqual([
			"start:BTC",
			"restart:BTC",
			"stop:BTC",
			"start:BTC",
		]);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});

	it("does not send keepalive when it is omitted", async () => {
		const { fiber } = await Effect.runPromise(startClient());
		await flush();
		const ws = FakeWebSocket.instances[0];
		ws.triggerOpen();
		await flush();

		await new Promise<void>((r) => setTimeout(r, 40));
		expect(ws.sent.some((raw) => raw === "ping")).toBe(false);

		await Effect.runPromise(Fiber.interrupt(fiber));
	});
});

describe("makeSendGate", () => {
	const passTimes = (
		config: Parameters<typeof makeSendGate>[0],
		count: number,
		runFor: Duration.Duration,
	) =>
		Effect.gen(function* () {
			const gate = yield* makeSendGate(config);
			const times: number[] = [];
			const fiber = yield* Effect.fork(
				Effect.forEach(
					Array.from({ length: count }),
					() =>
						gate(
							Effect.flatMap(Clock.currentTimeMillis, (t) =>
								Effect.sync(() => times.push(t)),
							),
						),
					{ discard: true },
				),
			);
			yield* TestClock.adjust(runFor);
			yield* Fiber.interrupt(fiber);
			return times;
		}).pipe(Effect.provide(TestContext.TestContext), Effect.runPromise);

	const base = {
		name: "gate",
		wsUrl: "wss://example.test",
		reconnectMaxBackoff: Duration.seconds(30),
		reconnectStableThreshold: Duration.seconds(30),
	};

	it("lets at most maxMessages through in any rolling window", async () => {
		const times = await passTimes(
			{ ...base, maxMessages: 3, maxMessagesWindow: Duration.millis(100) },
			7,
			Duration.millis(250),
		);
		expect(times).toEqual([0, 0, 0, 100, 100, 100, 200]);
	});

	it("adds a burst limit only when one is configured", async () => {
		const times = await passTimes(
			{
				...base,
				maxMessages: 5,
				maxMessagesWindow: Duration.millis(1000),
				maxBurst: 2,
				maxBurstWindow: Duration.millis(100),
			},
			7,
			Duration.millis(1500),
		);
		// Two per 100ms until the five per second are used up.
		expect(times).toEqual([0, 0, 100, 100, 200, 1000, 1000]);
	});
});
