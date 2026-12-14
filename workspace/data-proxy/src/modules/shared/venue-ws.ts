import {
	Deferred,
	Duration,
	Effect,
	type Fiber,
	Metric,
	MutableHashMap,
	Option,
	Queue,
	Runtime,
	Schedule,
	Stream,
} from "effect";
import {
	type SocketHealthRegistry,
	trackModuleSocket,
} from "../../services/socket-health";
import { forkInboundControl } from "./inbound-control";
import type { PriceCache } from "./price-cache";
import { recordTickHandle } from "./tick-metrics";

type OutboundMessageType = "subscribe" | "unsubscribe";

type OutboundMessage = {
	frame: string;
	type: OutboundMessageType;
	/** Socket generation the frame was queued for. A frame left over from an
	 * earlier socket is dropped; `handleOpen` queues the desired keys again. */
	generation: number;
};

export interface ReconnectBackoffConfig {
	reconnectMaxBackoff: Duration.Duration;
	reconnectStableThreshold: Duration.Duration;
}

export const defaultReconnectSchedule = (config: ReconnectBackoffConfig) =>
	Schedule.exponential(Duration.seconds(1)).pipe(
		Schedule.either(Schedule.spaced(config.reconnectMaxBackoff)),
		Schedule.resetAfter(config.reconnectStableThreshold),
	);

export interface VenueWS<TKey = string> {
	/** Forks the WS daemon. The daemon owns reconnect with backoff and resubscribes on each open. */
	start(): Effect.Effect<Fiber.RuntimeFiber<unknown, unknown>, never, never>;
	/** Adds the keys to the desired set and enqueues subscribe frame(s) for the new ones. Idempotent. */
	subscribe(keys: TKey[]): Effect.Effect<void, never, never>;
	/** Removes the keys from the desired set and enqueues unsubscribe frame(s) for the removed ones. Idempotent. */
	unsubscribe(keys: TKey[]): Effect.Effect<void, never, never>;
	/** True while the socket is disconnected, errored, or has a pending send failure. */
	hasError(): Effect.Effect<boolean, never, never>;
	/** Health of the socket carrying `key`, for clients that spread keys over several sockets. */
	keyHasError?(key: TKey): Effect.Effect<boolean, never, never>;
}

export type InboundFrameAction = "write" | "ignore" | "resubscribe" | "reseed";

export type ParsedTickersFrame<TKey, TFrame> = {
	key: TKey;
	frame: TFrame;
	/**
	 * Omitted means write. `ignore` drops the frame. `resubscribe`
	 * clears the cached value and subscribes again for a snapshot.
	 * `reseed` clears the cached value and asks `seed.restart` for
	 * a fresh snapshot without changing the socket subscription.
	 */
	action?: InboundFrameAction;
};

export type ParsedTickerFrames<TKey, TFrame> = Array<
	ParsedTickersFrame<TKey, TFrame>
>;

export type VenueParsedInbound<TKey, TFrame> =
	| { kind: "ping" }
	| { kind: "pong" }
	| { kind: "error"; code: string | number | null; message: string | null }
	| { kind: "tickers"; frames: ParsedTickerFrames<TKey, TFrame> };

export interface VenueWSConfig extends ReconnectBackoffConfig {
	name: string;
	wsUrl: string;
	maxMessages: number;
	maxMessagesWindow: Duration.Duration;
	/** Optional short-window cap so a reconnect does not send every
	 * subscribe at once. Needs `maxBurstWindow`. */
	maxBurst?: number;
	maxBurstWindow?: Duration.Duration;
}

type Gate = <A, E, R>(effect: Effect.Effect<A, E, R>) => Effect.Effect<A, E, R>;

/**
 * At most `permits` effects pass in any rolling `window`: each pass holds a
 * permit until one window after it ran.
 */
const makeGate = (permits: number, window: Duration.Duration) =>
	Effect.gen(function* () {
		const semaphore = yield* Effect.makeSemaphore(permits);
		const releaseAfterWindow = Effect.forkDaemon(
			Effect.sleep(window).pipe(Effect.zipRight(semaphore.release(1))),
		);
		const gate: Gate = (effect) =>
			// Waiting for a permit stays interruptible; once taken, it is
			// always handed back.
			Effect.uninterruptibleMask((restore) =>
				Effect.gen(function* () {
					yield* restore(semaphore.take(1));
					return yield* restore(effect).pipe(
						Effect.ensuring(releaseAfterWindow),
					);
				}),
			);
		return gate;
	});

/** The venue's message limit, plus the burst limit when one is configured. */
export const makeSendGate = (config: VenueWSConfig) =>
	Effect.gen(function* () {
		const messages = yield* makeGate(
			config.maxMessages,
			config.maxMessagesWindow,
		);
		if (config.maxBurst === undefined || config.maxBurstWindow === undefined) {
			return messages;
		}
		const burst = yield* makeGate(config.maxBurst, config.maxBurstWindow);
		const both: Gate = (effect) => messages(burst(effect));
		return both;
	});

export interface CreateVenueWSParams<TKey, TFrame> {
	venue: string;
	config: VenueWSConfig;
	cache: PriceCache<TKey, TFrame>;
	health: SocketHealthRegistry;
	reconnectSchedule?: Schedule.Schedule<unknown, unknown, never>;
	keepalive?: {
		interval: VenueWSConfig["reconnectMaxBackoff"];
		pingFrame: string;
		/** When set, an inbound ping is answered immediately with this frame. */
		pongFrame?: string;
	};
	buildSubscribeFrame: (keys: TKey[]) => string | string[];
	buildUnsubscribeFrame: (keys: TKey[]) => string | string[];
	parseInboundFrame: (raw: string) => VenueParsedInbound<TKey, TFrame> | null;
	/**
	 * Optional snapshot source for venues whose socket does not send one.
	 * `start` runs for newly subscribed keys and for every desired key on
	 * reconnect. `stop` runs for removed keys and for every desired key when
	 * the socket closes after it has opened. `restart` runs on `reseed`.
	 */
	seed?: {
		start: (keys: TKey[]) => Effect.Effect<void, never, never>;
		stop: (keys: TKey[]) => Effect.Effect<void, never, never>;
		restart: (keys: TKey[]) => Effect.Effect<void, never, never>;
	};
}

export const createVenueWS = <TKey, TFrame>(
	params: CreateVenueWSParams<TKey, TFrame>,
): Effect.Effect<VenueWS<TKey>, never, never> =>
	Effect.gen(function* () {
		const {
			venue,
			config,
			cache,
			health,
			keepalive,
			buildSubscribeFrame,
			buildUnsubscribeFrame,
			parseInboundFrame,
			seed,
		} = params;
		const { name, wsUrl } = config;
		// Every outbound frame passes the gate, pings and pongs included, since
		// the venue counts them all. It outlives reconnects, as the venue's count does.
		const gate = yield* makeSendGate(config);
		const reconnectSchedule =
			params.reconnectSchedule ?? defaultReconnectSchedule(config);

		const inboundControl = yield* forkInboundControl(
			(event: Extract<VenueParsedInbound<TKey, TFrame>, { kind: "error" }>) =>
				Effect.logWarning(`${venue} WS error frame`, {
					code: event.code,
					message: event.message,
				}),
		);

		const runtime = yield* Effect.runtime<never>();
		const socketWatch = yield* trackModuleSocket(health, {
			module: name,
			venue,
		});
		const desiredKeys = MutableHashMap.empty<TKey, true>();
		let currentWS: WebSocket | null = null;
		// Bumped on every open and close so queued frames know their socket.
		let generation = 0;
		let unhealthy = false;
		// A close before the first open must not cancel a seed that subscribe
		// already started; there is no reconnect yet to start it again.
		let opened = false;
		const outbound = yield* Queue.unbounded<OutboundMessage>();
		const activeSubscriptions = Metric.gauge(`${venue}_active_subscriptions`, {
			description: `Number of active ${venue} WebSocket stream subscriptions`,
		});
		const messagesSent = Metric.counter(`${venue}_messages_sent`, {
			description: `Outbound ${venue} WebSocket control messages sent`,
			incremental: true,
		});
		const connectionAttempts = Metric.counter(`${venue}_connection_attempts`, {
			description: `${venue} WebSocket connection attempts`,
			incremental: true,
		});

		const withModuleName = <Type, In, Out>(
			metric: Metric.Metric<Type, In, Out>,
		) => Metric.tagged(metric, "module", name);

		const setActiveSubscriptions = () =>
			Metric.set(
				withModuleName(activeSubscriptions),
				MutableHashMap.size(desiredKeys),
			);

		const incrementMessagesSent = (type: string) =>
			Metric.increment(
				Metric.tagged(withModuleName(messagesSent), "type", type),
			);

		const incrementConnectionAttempts = () =>
			Metric.increment(withModuleName(connectionAttempts));

		const isDesired = (key: TKey): boolean =>
			Option.isSome(MutableHashMap.get(desiredKeys, key));

		const desiredKeyList = (): TKey[] => {
			const keys: TKey[] = [];
			for (const [key] of desiredKeys) keys.push(key);
			return keys;
		};

		const enqueue = (frame: string, type: OutboundMessageType) =>
			Queue.offer(outbound, { frame, type, generation }).pipe(Effect.asVoid);

		const enqueueFrames = (
			frames: string | string[],
			type: OutboundMessageType,
		) =>
			Effect.gen(function* () {
				if (Array.isArray(frames)) {
					for (const frame of frames) {
						yield* enqueue(frame, type);
					}
					return;
				}
				yield* enqueue(frames, type);
			});

		const clearOutbound = () => Queue.takeAll(outbound).pipe(Effect.asVoid);

		const closeOnSendFailure = (ws: WebSocket, err: unknown, action: string) =>
			Effect.gen(function* () {
				unhealthy = true;
				yield* Effect.logWarning(`${venue} WS ${action} failed`, {
					error: String(err),
				});
				try {
					ws.close();
				} catch {
					// best-effort; the close listener will trigger the reconnect loop.
				}
			});

		const sendNow = (frame: string, type: string) =>
			Effect.gen(function* () {
				const ws = currentWS;
				if (ws === null || ws.readyState !== WebSocket.OPEN) return;
				try {
					ws.send(frame);
					yield* incrementMessagesSent(type);
				} catch (err) {
					yield* closeOnSendFailure(ws, err, type);
				}
			});

		/** Keepalive frames: not queued, but they still pass the gate. */
		const sendControl = (frame: string, type: string) =>
			gate(sendNow(frame, type));

		const resubscribeKeys = (keys: TKey[]) =>
			Effect.gen(function* () {
				if (keys.length === 0) return;
				yield* Effect.logWarning(`${venue} WS resubscribing stale keys`, {
					keys,
				});
				// Queued, not sent directly: a run of order book gaps must not
				// break the venue's message limit.
				yield* enqueueFrames(buildUnsubscribeFrame(keys), "unsubscribe");
				yield* enqueueFrames(buildSubscribeFrame(keys), "subscribe");
			});

		const isStale = (message: OutboundMessage) =>
			message.generation !== generation ||
			currentWS === null ||
			currentWS.readyState !== WebSocket.OPEN;

		// One frame at a time, in queue order. A frame queued for an earlier
		// socket is dropped; handleOpen re-enqueues the desired keys.
		const sendOutbound = (message: OutboundMessage) =>
			isStale(message)
				? Effect.void
				: gate(
						Effect.suspend(() =>
							isStale(message)
								? Effect.void
								: sendNow(message.frame, message.type),
						),
					);

		const sendLoop = Stream.fromQueue(outbound).pipe(
			Stream.mapEffect(sendOutbound),
			Stream.runDrain,
		);

		const subscribe = (keys: TKey[]) =>
			Effect.gen(function* () {
				const fresh: TKey[] = [];
				for (const key of keys) {
					if (Option.isSome(MutableHashMap.get(desiredKeys, key))) continue;
					MutableHashMap.set(desiredKeys, key, true);
					fresh.push(key);
				}
				if (fresh.length === 0) return;
				yield* setActiveSubscriptions();
				yield* enqueueFrames(buildSubscribeFrame(fresh), "subscribe");
				if (seed !== undefined) yield* seed.start(fresh);
			});

		const unsubscribe = (keys: TKey[]) =>
			Effect.gen(function* () {
				const removed: TKey[] = [];
				for (const key of keys) {
					if (Option.isNone(MutableHashMap.get(desiredKeys, key))) continue;
					MutableHashMap.remove(desiredKeys, key);
					removed.push(key);
				}
				if (removed.length === 0) return;
				yield* setActiveSubscriptions();
				yield* enqueueFrames(buildUnsubscribeFrame(removed), "unsubscribe");
				if (seed !== undefined) yield* seed.stop(removed);
			});

		const hasError = () => Effect.sync(() => unhealthy);

		const handleOpen = (ws: WebSocket) =>
			Effect.gen(function* () {
				yield* Effect.logInfo(`${venue} WS open`, { name });
				unhealthy = false;
				socketWatch.connected();
				currentWS = ws;
				generation += 1;
				const keys = desiredKeyList();
				if (keys.length > 0) {
					yield* enqueueFrames(buildSubscribeFrame(keys), "subscribe");
					if (opened && seed !== undefined) yield* seed.start(keys);
				}
				opened = true;
			});

		const handleDisconnect = (closed: Deferred.Deferred<void, void>) =>
			Effect.gen(function* () {
				unhealthy = true;
				socketWatch.disconnected();
				currentWS = null;
				generation += 1;
				if (opened && seed !== undefined) {
					const keys = desiredKeyList();
					if (keys.length > 0) yield* seed.stop(keys);
				}
				// Drop queued frames so a reconnect isn't preceded by a stale backlog.
				yield* clearOutbound();
				yield* Deferred.fail(closed, undefined);
			});

		const onMessage = (raw: string) => {
			const started = performance.now();
			const parsed = parseInboundFrame(raw);
			if (!parsed) return;
			if (parsed.kind === "pong") return;
			if (parsed.kind === "ping") {
				if (keepalive?.pongFrame !== undefined) {
					Runtime.runFork(runtime, sendControl(keepalive.pongFrame, "pong"));
				}
				return;
			}
			if (parsed.kind === "error") {
				inboundControl.offer(parsed);
				return;
			}

			const resubs: TKey[] = [];
			const reseeds: TKey[] = [];
			let applied = 0;
			for (const { key, frame, action = "write" } of parsed.frames) {
				if (!isDesired(key)) continue;
				if (action === "ignore") continue;
				if (action === "resubscribe") {
					cache.deleteCached(key);
					resubs.push(key);
					continue;
				}
				if (action === "reseed") {
					cache.deleteCached(key);
					reseeds.push(key);
					continue;
				}
				cache.setPriceSync(key, frame);
				applied += 1;
			}
			if (resubs.length > 0) {
				Runtime.runSync(runtime, resubscribeKeys(resubs));
			}
			if (reseeds.length > 0 && seed !== undefined) {
				Runtime.runSync(runtime, seed.restart(reseeds));
			}
			recordTickHandle(venue, name, performance.now() - started, applied);
		};

		const connectOnce = Effect.gen(function* () {
			const deferred = yield* Deferred.make<void, void>();

			yield* Effect.logInfo(`${venue} WS connecting`, { name });
			yield* incrementConnectionAttempts();

			const ws = yield* Effect.acquireRelease(
				Effect.sync(() => new WebSocket(wsUrl)),
				(socket) =>
					Effect.sync(() => {
						if (socket.readyState !== WebSocket.CLOSED) {
							socket.close();
						}
					}),
			);

			ws.addEventListener("open", () => {
				Runtime.runSync(runtime, handleOpen(ws));
			});
			ws.addEventListener("message", (event) => {
				if (typeof event.data !== "string") return;
				onMessage(event.data);
			});
			ws.addEventListener("error", () => {
				unhealthy = true;
				Runtime.runSync(
					runtime,
					Effect.logWarning(`${venue} WS error event`, { name }),
				);
			});
			ws.addEventListener("close", (event) => {
				Runtime.runSync(
					runtime,
					Effect.gen(function* () {
						yield* Effect.logWarning(`${venue} WS disconnected`, {
							code: event.code,
							closeReason: event.reason,
							wasClean: event.wasClean,
						});
						yield* handleDisconnect(deferred);
					}),
				);
			});

			yield* Deferred.await(deferred);
		}).pipe(Effect.scoped);

		const loop = connectOnce.pipe(
			Effect.tapError(() =>
				Effect.sync(() => {
					unhealthy = true;
				}),
			),
			Effect.retry(reconnectSchedule),
		);

		const sendPing = () =>
			Effect.gen(function* () {
				if (keepalive === undefined) return;
				yield* sendControl(keepalive.pingFrame, "ping");
			});

		const cachedStart = yield* Effect.cached(
			Effect.gen(function* () {
				yield* Effect.forkDaemon(sendLoop);
				if (keepalive !== undefined) {
					yield* Effect.forkDaemon(
						sendPing().pipe(
							Effect.schedule(Schedule.spaced(keepalive.interval)),
						),
					);
				}
				return yield* Effect.forkDaemon(loop);
			}),
		);
		const start = () => cachedStart;

		return { start, subscribe, unsubscribe, hasError } satisfies VenueWS<TKey>;
	});
