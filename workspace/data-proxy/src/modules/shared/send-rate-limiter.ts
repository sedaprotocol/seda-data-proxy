import { Duration } from "effect";

export interface SendRateWindow {
	/** Most frames allowed inside any span of `window`. */
	limit: number;
	window: Duration.Duration;
}

/**
 * Sliding-window log of outbound frames, checked against one or more windows
 * (for example 180 per minute and 20 per second). Sends are recorded with the
 * time they left, so frames sent without waiting (pings, pongs) still use up
 * the budget that paced frames see.
 *
 * Time is passed in so callers can use `Clock` and tests can pin it.
 */
export class SendRateLimiter {
	private readonly windows: ReadonlyArray<{ limit: number; windowMs: number }>;
	private readonly horizonMs: number;
	/** Send times in ascending order. */
	private sent: number[] = [];

	constructor(windows: ReadonlyArray<SendRateWindow>) {
		this.windows = windows.map(({ limit, window }) => ({
			limit: Math.max(1, Math.floor(limit)),
			windowMs: Duration.toMillis(window),
		}));
		this.horizonMs = Math.max(0, ...this.windows.map((w) => w.windowMs));
	}

	/** Milliseconds to wait before one more frame fits every window. 0 means send now. */
	delayMs(now: number): number {
		this.prune(now);
		let wait = 0;
		for (const { limit, windowMs } of this.windows) {
			const start = this.firstIndexAfter(now - windowMs);
			const inWindow = this.sent.length - start;
			if (inWindow < limit) continue;
			// The frame that must leave the window before another one fits.
			const blocking = this.sent[this.sent.length - limit];
			wait = Math.max(wait, blocking + windowMs - now);
		}
		return wait;
	}

	record(now: number): void {
		const last = this.sent[this.sent.length - 1];
		// Keep the log sorted even if the clock steps back.
		this.sent.push(last !== undefined && now < last ? last : now);
	}

	private prune(now: number): void {
		const start = this.firstIndexAfter(now - this.horizonMs);
		if (start > 0) this.sent = this.sent.slice(start);
	}

	/** Index of the first send strictly after `time`. */
	private firstIndexAfter(time: number): number {
		let lo = 0;
		let hi = this.sent.length;
		while (lo < hi) {
			const mid = (lo + hi) >>> 1;
			if (this.sent[mid] <= time) lo = mid + 1;
			else hi = mid;
		}
		return lo;
	}
}
