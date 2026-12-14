import { describe, expect, it } from "bun:test";
import { Duration } from "effect";
import { SendRateLimiter } from "./send-rate-limiter";

const fill = (limiter: SendRateLimiter, times: number[]) => {
	for (const time of times) limiter.record(time);
};

describe("SendRateLimiter", () => {
	it("allows sends until the window is full", () => {
		const limiter = new SendRateLimiter([
			{ limit: 3, window: Duration.millis(100) },
		]);
		expect(limiter.delayMs(0)).toBe(0);
		fill(limiter, [0, 0]);
		expect(limiter.delayMs(0)).toBe(0);
		fill(limiter, [0]);
		expect(limiter.delayMs(0)).toBe(100);
	});

	it("waits for the oldest send in the window to expire", () => {
		const limiter = new SendRateLimiter([
			{ limit: 2, window: Duration.millis(100) },
		]);
		fill(limiter, [0, 40]);
		expect(limiter.delayMs(50)).toBe(50);
		expect(limiter.delayMs(100)).toBe(0);
		fill(limiter, [100]);
		expect(limiter.delayMs(100)).toBe(40);
	});

	it("uses the longest wait across windows", () => {
		const limiter = new SendRateLimiter([
			{ limit: 5, window: Duration.millis(1000) },
			{ limit: 2, window: Duration.millis(100) },
		]);
		fill(limiter, [0, 0]);
		// Burst window is full; the long window still has room.
		expect(limiter.delayMs(10)).toBe(90);
		fill(limiter, [100, 100, 200]);
		// Long window is full until the first send at 0 leaves it.
		expect(limiter.delayMs(250)).toBe(750);
	});

	it("counts sends recorded without waiting", () => {
		const limiter = new SendRateLimiter([
			{ limit: 2, window: Duration.millis(100) },
		]);
		// Unpaced frames (pongs) can go over; paced ones then wait longer.
		fill(limiter, [0, 10, 20]);
		expect(limiter.delayMs(20)).toBe(90);
	});

	it("keeps the log sorted when the clock steps back", () => {
		const limiter = new SendRateLimiter([
			{ limit: 2, window: Duration.millis(100) },
		]);
		fill(limiter, [50, 40]);
		expect(limiter.delayMs(60)).toBe(90);
	});
});
