import "./cometd-bootstrap";
import {
	DXLinkAuthState,
	DXLinkChannelState,
	DXLinkConnectionState,
	DXLinkFeed,
	DXLinkWebSocketClient,
	FeedContract,
	FeedDataFormat,
} from "@dxfeed/dxlink-api";
import {
	Clock,
	Duration,
	Effect,
	Layer,
	MutableHashMap,
	Option,
	Queue,
	Runtime,
} from "effect";
import type { Route } from "../../config/config-parser";
import {
	type DxFeedEventType,
	type DxFeedKey,
	type DxFeedModuleConfig,
	dxfeedKey,
} from "../../config/dxfeed-module-config";
import { HAS_PRICE_KEY } from "../../constants";
import { createErrorResponse } from "../../controllers/create-error-response";
import {
	type SocketHealthRegistry,
	trackModuleSocket,
} from "../../services/socket-health";
import { forkIdleCleanup } from "../../utils/idle-cleanup";
import { replaceParams } from "../../utils/replace-params";
import { FailedToHandleRequest, ModuleService } from "../module";
import { forkInboundControl } from "../shared/inbound-control";
import { createPriceCache } from "../shared/price-cache";
import { recordTickHandle } from "../shared/tick-metrics";
import { FailedToHandleDxFeedRequestError } from "./errors";
import {
	type DxFeedFullEventData,
	extractFullEventDataFromEvent,
} from "./schema";

export const DxFeedModuleService = (
	config: DxFeedModuleConfig,
	health: SocketHealthRegistry,
) =>
	Layer.effect(
		ModuleService,
		Effect.gen(function* () {
			yield* Effect.logInfo("Initializing dxFeed module", {
				name: config.name,
				webSocketUrl: config.webSocketUrl,
			});

			const runtime = yield* Effect.runtime();
			const priceCache = yield* createPriceCache<
				DxFeedKey,
				DxFeedFullEventData
			>({
				ttl: config.priceCacheTtl,
				timeout: config.priceWaitTimeout,
			});
			const subscriptions = MutableHashMap.empty<DxFeedKey, number>();
			const unsubscribeByKey = MutableHashMap.empty<DxFeedKey, () => void>();
			const newSubscriptionRequests = yield* Queue.unbounded<{
				symbol: string;
				eventType: DxFeedEventType;
			}>();
			const lastRequestByKey = MutableHashMap.empty<DxFeedKey, number>();

			type TickIssue =
				| { kind: "invalid-event"; event: unknown }
				| { kind: "unsubscribed"; key: DxFeedKey };

			const inboundControl = yield* forkInboundControl((issue: TickIssue) => {
				if (issue.kind === "invalid-event") {
					return Effect.logError(
						"Failed to extract symbol and type from event",
						issue.event,
					);
				}
				return Effect.logError("Received event for unsubscribed key", {
					key: issue.key,
				});
			});

			let subscriptionId = 0;

			const client = new DXLinkWebSocketClient({
				keepaliveInterval: Duration.toMillis(config.keepaliveInterval) / 1000,
			});
			const socketWatch = yield* trackModuleSocket(health, {
				module: config.name,
				venue: "dxfeed",
			});
			const logNow = (effect: Effect.Effect<void>) => {
				Runtime.runSync(runtime, effect);
			};

			let scheduleRevive: (reason: string) => void = () => {};
			// The server sends an AUTH_STATE during setup before it has checked
			// our token, so only a later UNAUTHORIZED means the token was rejected.
			let awaitingSetupAuthState = false;

			const applyConnectionState = (state: DXLinkConnectionState) => {
				if (state === DXLinkConnectionState.CONNECTED) {
					socketWatch.connected();
				} else {
					socketWatch.disconnected();
					if (state === DXLinkConnectionState.CONNECTING) {
						awaitingSetupAuthState = true;
					}
					if (state === DXLinkConnectionState.NOT_CONNECTED) {
						scheduleRevive("client disconnected");
					}
				}
				const details = client.getConnectionDetails();
				logNow(
					(state === DXLinkConnectionState.NOT_CONNECTED
						? Effect.logWarning
						: Effect.logInfo)("dxFeed connection state", {
						state,
						webSocketUrl: config.webSocketUrl,
						protocolVersion: details.protocolVersion,
						clientVersion: details.clientVersion,
						serverVersion: details.serverVersion,
					}),
				);
			};

			if (config.dxfeedAuthToken !== undefined) {
				client.setAuthToken(config.dxfeedAuthToken);
			}

			client.addConnectionStateChangeListener(applyConnectionState);
			client.addAuthStateChangeListener((state) => {
				let rejected = false;
				if (state !== DXLinkAuthState.AUTHORIZING) {
					rejected =
						state === DXLinkAuthState.UNAUTHORIZED &&
						!awaitingSetupAuthState &&
						client.getConnectionState() !== DXLinkConnectionState.NOT_CONNECTED;
					awaitingSetupAuthState = false;
				}
				logNow(
					rejected
						? Effect.logWarning("dxFeed auth token rejected", { state })
						: Effect.logInfo("dxFeed auth state", { state }),
				);
			});
			client.connect(config.webSocketUrl);
			applyConnectionState(client.getConnectionState());

			type DxFeedSubscription = {
				type: DxFeedEventType;
				symbol: string;
			};
			const subscriptionByKey = MutableHashMap.empty<
				DxFeedKey,
				DxFeedSubscription
			>();
			let reviveTimer: ReturnType<typeof setTimeout> | undefined;
			let reviveAttempt = 0;

			const onFeedEvents = (events: readonly unknown[]) => {
				const started = performance.now();
				let applied = 0;
				for (const event of events) {
					const eventData = extractFullEventDataFromEvent(event);
					if (eventData === undefined) {
						inboundControl.offer({ kind: "invalid-event", event });
						continue;
					}

					const key = dxfeedKey(eventData.symbol, eventData.type);
					if (!MutableHashMap.has(subscriptions, key)) {
						inboundControl.offer({ kind: "unsubscribed", key });
						continue;
					}
					priceCache.setPriceSync(key, eventData);
					applied += 1;
				}
				recordTickHandle(
					"dxfeed",
					config.name,
					performance.now() - started,
					applied,
				);
			};

			const openFeed = () => {
				const next = new DXLinkFeed(client, FeedContract.AUTO);
				next.configure({
					acceptAggregationPeriod: config.acceptAggregationPeriod,
					acceptDataFormat: FeedDataFormat.FULL,
				});
				next.addConfigChangeListener((feedConfig) => {
					logNow(Effect.logInfo("dxFeed feed config", feedConfig));
				});
				next.getChannel().addStateChangeListener((state) => {
					if (state === DXLinkChannelState.OPENED) {
						reviveAttempt = 0;
					}
					logNow(
						(state === DXLinkChannelState.OPENED
							? Effect.logInfo
							: Effect.logWarning)("dxFeed feed channel state", { state }),
					);
					if (state === DXLinkChannelState.CLOSED) {
						scheduleRevive("feed channel closed");
					}
				});
				next.addEventListener(onFeedEvents);
				return next;
			};

			let feed = openFeed();

			// The client reconnects by itself while it stays authorized. Only step in
			// once it has given up (NOT_CONNECTED, which also drops the auth token)
			// or the server has closed the feed channel, which the client never reopens.
			const revive = () => {
				if (feed.getChannel().getState() === DXLinkChannelState.CLOSED) {
					feed = openFeed();
					for (const [, subscription] of subscriptionByKey) {
						feed.addSubscriptions([subscription]);
					}
				}
				if (
					client.getConnectionState() === DXLinkConnectionState.NOT_CONNECTED
				) {
					if (config.dxfeedAuthToken !== undefined) {
						client.setAuthToken(config.dxfeedAuthToken);
					}
					client.connect(config.webSocketUrl);
				}
			};

			scheduleRevive = (reason: string) => {
				if (reviveTimer !== undefined) return;
				const delayMs = Math.min(
					30_000,
					1000 * 2 ** Math.min(reviveAttempt, 5),
				);
				reviveAttempt += 1;
				logNow(
					Effect.logWarning("dxFeed connection failed; reconnecting", {
						reason,
						delayMs,
					}),
				);
				reviveTimer = setTimeout(() => {
					reviveTimer = undefined;
					revive();
				}, delayMs);
			};

			client.addErrorListener((error) => {
				Runtime.runSync(runtime, Effect.logError("dxFeed error", error));
			});

			const subscribeSymbol = (
				symbol: string,
				eventType: DxFeedEventType = "Quote",
			) =>
				Effect.gen(function* () {
					const key = dxfeedKey(symbol, eventType);
					if (MutableHashMap.has(unsubscribeByKey, key)) {
						return;
					}

					yield* Effect.logInfo(
						`Subscribing to dxFeed symbol ${symbol} (${eventType})`,
					);

					const subscription: DxFeedSubscription = {
						type: eventType,
						symbol,
					};

					MutableHashMap.set(subscriptionByKey, key, subscription);
					feed.addSubscriptions([subscription]);

					MutableHashMap.set(unsubscribeByKey, key, () =>
						feed.removeSubscriptions(subscription),
					);
				});

			const unsubscribeByCompositeKey = (key: DxFeedKey) => {
				const unsub = MutableHashMap.get(unsubscribeByKey, key);

				if (Option.isSome(unsub)) {
					unsub.value();
					MutableHashMap.remove(unsubscribeByKey, key);
					MutableHashMap.remove(subscriptionByKey, key);
					MutableHashMap.remove(subscriptions, key);
				}
			};

			for (const sub of config.subscriptions) {
				const symbol = sub.symbol;
				const eventType = sub.type;

				const key = dxfeedKey(symbol, eventType);
				const newSubscriptionId = subscriptionId++;
				MutableHashMap.set(subscriptions, key, newSubscriptionId);
				yield* subscribeSymbol(symbol, eventType);
			}

			const start = () =>
				Effect.gen(function* () {
					yield* Effect.logInfo("Starting dxFeed module");

					// Subscribe to new symbols as they are requested
					yield* Effect.forkDaemon(
						Effect.gen(function* () {
							const { symbol, eventType } = yield* newSubscriptionRequests.take;
							const key = dxfeedKey(symbol, eventType);

							yield* Effect.logInfo(
								`Subscribing to dxFeed symbol ${symbol} (${eventType})`,
							);

							const newSubscriptionId = subscriptionId++;
							MutableHashMap.set(subscriptions, key, newSubscriptionId);

							const now = yield* Clock.currentTimeMillis;
							MutableHashMap.set(lastRequestByKey, key, now);

							yield* subscribeSymbol(symbol, eventType);
						}).pipe(Effect.forever),
					);

					yield* forkIdleCleanup({
						lastRequest: lastRequestByKey,
						ttl: config.subscriptionsCleanupTtl,
						interval: config.subscriptionsCleanupInterval,
						onExpire: (key) =>
							Effect.gen(function* () {
								yield* Effect.logInfo("Cleaning up idle dxFeed subscription", {
									key,
								});
								yield* priceCache.deletePrice(key);
								unsubscribeByCompositeKey(key);
							}),
					});
				}).pipe(Effect.annotateLogs("_name", "dxfeed"));

			const handleRequest = (
				route: Route,
				params: Record<string, string>,
				request: Request,
			) =>
				Effect.gen(function* () {
					if (route.type !== "dxfeed") {
						return yield* Effect.fail(
							new FailedToHandleRequest({
								msg: "Route is not a dxFeed module",
							}),
						);
					}

					yield* Effect.logDebug("Handling dxFeed request", { route, params });

					const eventType: DxFeedEventType =
						route.type === "dxfeed" ? (route.eventType ?? "Quote") : "Quote";

					const symbols = replaceParams(route.fetchFromModule, params)
						.split(",")
						.map((s) => s.trim())
						.filter(Boolean);

					if (symbols.length > config.maxFeedsPerRequest) {
						return yield* Effect.succeed(
							createErrorResponse(
								new FailedToHandleDxFeedRequestError({
									error: `Too many symbols requested, max is ${config.maxFeedsPerRequest} but got ${symbols.length}`,
								}),
								400,
							),
						);
					}

					const prices: DxFeedFullEventData[] = [];
					const now = yield* Clock.currentTimeMillis;

					// First subscribe to all the symbols that we have not subscribed to yet
					const keys: DxFeedKey[] = [];
					for (const symbol of symbols) {
						const key = dxfeedKey(symbol, eventType);

						if (!MutableHashMap.has(lastRequestByKey, key)) {
							yield* newSubscriptionRequests.offer({ symbol, eventType });
						}

						MutableHashMap.set(lastRequestByKey, key, now);

						keys.push(key);
					}

					// Now since the subscriptions are in-flight, we can fetch the prices concurrently.
					const results = yield* Effect.forEach(
						keys,
						(key) => priceCache.getOrWaitPrice(key),
						{ concurrency: "unbounded" },
					);

					const unavailable: string[] = [];
					for (let i = 0; i < symbols.length; i++) {
						const symbol = symbols[i];
						const price = results[i];

						if (price === null) {
							unavailable.push(symbol);
							prices.push({
								symbol,
								[HAS_PRICE_KEY]: false,
								type: eventType,
							});
						} else {
							prices.push({
								...price,
								[HAS_PRICE_KEY]: true,
							});
						}
					}

					if (unavailable.length > 0) {
						yield* Effect.logWarning("dxFeed price unavailable", {
							symbols: unavailable,
							eventType,
						});
					}

					return yield* Effect.succeed(
						new Response(JSON.stringify(prices), { status: 200 }),
					);
				}).pipe(
					Effect.withSpan("handleDxFeedRequest"),
					Effect.catchAll((error) => {
						return Effect.succeed(createErrorResponse(error, error.status));
					}),
				);

			return {
				start,
				handleRequest,
			};
		}),
	);
