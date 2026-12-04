import * as v from "valibot";
import {
	connectionStaggerField,
	tickerModuleBaseFields,
	tickerModuleRouteSchema,
	validateTickerModuleRoute,
} from "./ticker-module-config";

export const BINANCE_STREAM_TYPES = [
	"bookTicker",
	"trade",
	"depth@100ms",
	"depth@1000ms",
] as const;

export type BinanceStreamType = (typeof BINANCE_STREAM_TYPES)[number];

export const BinanceModuleConfigSchema = v.strictObject({
	type: v.literal("binance"),
	...tickerModuleBaseFields({
		wsUrl: "wss://stream.binance.com:9443/stream",
		// Leave room for automatic pong replies within Binance's 5 messages/second.
		maxMessages: 4,
		maxMessagesWindow: "1 second",
	}),
	streamType: v.optional(v.picklist(BINANCE_STREAM_TYPES), "bookTicker"),
	// Drop trades older than this when streamType is "trade".
	tradesKeepSeconds: v.optional(v.number(), 10),
	// Binance resets a connection whose unsent backlog grows too large, so busy
	// feeds are spread over several connections of at most this many streams.
	maxStreamsPerConnection: v.optional(
		v.pipe(v.number(), v.integer(), v.minValue(1), v.maxValue(1024)),
		20,
	),
	// Streams per SUBSCRIBE frame, so a fresh connection ramps up instead of
	// receiving every stream at once.
	subscribeBatchSize: v.optional(
		v.pipe(v.number(), v.integer(), v.minValue(1)),
		10,
	),
	// Minimum gap between opening two connections of the same module.
	connectionStagger: connectionStaggerField("500 millis"),
});

export type BinanceModuleConfig = v.InferOutput<
	typeof BinanceModuleConfigSchema
>;

export const BinanceModuleRouteSchema = tickerModuleRouteSchema("binance");

export type BinanceModuleRoute = v.InferOutput<typeof BinanceModuleRouteSchema>;

export const validateBinanceModuleRoute = validateTickerModuleRoute;
