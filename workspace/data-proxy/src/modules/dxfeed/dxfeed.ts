import "./cometd-bootstrap";
import {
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
			const applyConnectionState = (state: DXLinkConnectionState) => {
				if (state === DXLinkConnectionState.CONNECTED) {
					socketWatch.connected();
					return;
				}
				socketWatch.disconnected();
			};

			if (config.dxfeedAuthToken !== undefined) {
				client.setAuthToken(config.dxfeedAuthToken);
			}

			client.addConnectionStateChangeListener(applyConnectionState);
			client.connect(config.webSocketUrl);
			applyConnectionState(client.getConnectionState());

			const feed = new DXLinkFeed(client, FeedContract.AUTO);

			feed.configure({
				acceptAggregationPeriod: config.acceptAggregationPeriod,
				acceptDataFormat: FeedDataFormat.FULL,
			});

			feed.addEventListener((events) => {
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
			});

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

					const subscription = {
						type: eventType,
						symbol,
					};

					feed.addSubscriptions([subscription]);

					MutableHashMap.set(unsubscribeByKey, key, () =>
						feed.removeSubscriptions(subscription),
					);
				});

			const unsubscribeByCompositeKey = (key: string) => {
				const unsub = MutableHashMap.get(unsubscribeByKey, key);

				if (Option.isSome(unsub)) {
					unsub.value();
					MutableHashMap.remove(unsubscribeByKey, key);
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

					for (let i = 0; i < symbols.length; i++) {
						const symbol = symbols[i];
						const price = results[i];

						if (price === null) {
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
