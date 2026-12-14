import * as v from "valibot";
import {
	keepaliveIntervalField,
	tickerModuleBaseFields,
	tickerModuleRouteSchema,
	validateTickerModuleRoute,
} from "./ticker-module-config";

export const LIGHTER_STREAM_TYPES = ["ticker", "order_book", "trade"] as const;

export type LighterStreamType = (typeof LIGHTER_STREAM_TYPES)[number];

export const LighterModuleConfigSchema = v.strictObject({
	type: v.literal("lighter"),
	...tickerModuleBaseFields({
		// ?readonly=true avoids geo-restriction on the public stream.
		wsUrl: "wss://mainnet.zklighter.elliot.ai/stream?readonly=true",
		// Lighter allows 200 client WS messages per minute and 50 in flight,
		// counted per IP. Replicas that share an egress IP share this budget:
		// lower maxMessages to about 180 / replicas for those deployments.
		maxMessages: 180,
		maxMessagesWindow: "1 minute",
		// Spread the subscribes sent on (re)connect so they never pile up past
		// the in-flight cap.
		maxBurst: 20,
		maxBurstWindow: "1 second",
	}),
	// Lighter closes a connection with no client frames for 2 minutes;
	// ping on a shorter cadence.
	keepaliveInterval: keepaliveIntervalField("60 seconds"),
	streamType: v.optional(v.picklist(LIGHTER_STREAM_TYPES), "ticker"),
	// Used only for the streamType "trade" to drop trades older than this.
	tradesKeepSeconds: v.optional(v.number(), 60),
});

export type LighterModuleConfig = v.InferOutput<
	typeof LighterModuleConfigSchema
>;

export const LighterModuleRouteSchema = tickerModuleRouteSchema("lighter");

export type LighterModuleRoute = v.InferOutput<typeof LighterModuleRouteSchema>;

export const validateLighterModuleRoute = validateTickerModuleRoute;
