import { Clock, Duration, Effect, MutableHashMap, Option } from "effect";
import type { VenueWS } from "./venue-ws";

export interface CreateShardedVenueWSParams<TKey> {
	maxKeysPerShard: number;
	/** Minimum gap between two shard connections opening. */
	stagger: Duration.Duration;
	/** Builds shard `index` (0-based). Called lazily when existing shards are full. */
	createShard: (index: number) => Effect.Effect<VenueWS<TKey>, never, never>;
}

/**
 * Spreads keys over several sockets of at most `maxKeysPerShard` keys each.
 * A key stays on its shard until it is unsubscribed; freed slots are reused
 * by later keys. Each shard reconnects on its own, so a drop only affects
 * the keys it carries.
 */
export const createShardedVenueWS = <TKey>(
	params: CreateShardedVenueWSParams<TKey>,
): Effect.Effect<VenueWS<TKey>, never, never> =>
	Effect.gen(function* () {
		const { maxKeysPerShard, stagger, createShard } = params;
		const shards: VenueWS<TKey>[] = [];
		const shardSizes: number[] = [];
		const keyToShard = MutableHashMap.empty<TKey, number>();
		const lock = yield* Effect.makeSemaphore(1);
		let started = false;
		let nextStartAt = 0;

		const startShard = (shard: VenueWS<TKey>) =>
			Effect.gen(function* () {
				const now = yield* Clock.currentTimeMillis;
				const delay = Math.max(0, nextStartAt - now);
				nextStartAt = now + delay + Duration.toMillis(stagger);
				yield* Effect.forkDaemon(
					Effect.sleep(Duration.millis(delay)).pipe(
						Effect.zipRight(shard.start()),
					),
				);
			});

		const shardWithRoom = () =>
			Effect.gen(function* () {
				const index = shardSizes.findIndex((size) => size < maxKeysPerShard);
				if (index !== -1) return index;
				const shard = yield* createShard(shards.length);
				shards.push(shard);
				shardSizes.push(0);
				if (started) yield* startShard(shard);
				return shards.length - 1;
			});

		const subscribe = (keys: TKey[]) =>
			lock.withPermits(1)(
				Effect.gen(function* () {
					const byShard = new Map<number, TKey[]>();
					for (const key of keys) {
						if (MutableHashMap.has(keyToShard, key)) continue;
						const index = yield* shardWithRoom();
						MutableHashMap.set(keyToShard, key, index);
						shardSizes[index] += 1;
						const group = byShard.get(index);
						if (group === undefined) byShard.set(index, [key]);
						else group.push(key);
					}
					for (const [index, group] of byShard) {
						yield* shards[index].subscribe(group);
					}
				}),
			);

		const unsubscribe = (keys: TKey[]) =>
			lock.withPermits(1)(
				Effect.gen(function* () {
					const byShard = new Map<number, TKey[]>();
					for (const key of keys) {
						const index = MutableHashMap.get(keyToShard, key);
						if (Option.isNone(index)) continue;
						MutableHashMap.remove(keyToShard, key);
						shardSizes[index.value] -= 1;
						const group = byShard.get(index.value);
						if (group === undefined) byShard.set(index.value, [key]);
						else group.push(key);
					}
					for (const [index, group] of byShard) {
						yield* shards[index].unsubscribe(group);
					}
				}),
			);

		const cachedStart = yield* Effect.cached(
			lock.withPermits(1)(
				Effect.gen(function* () {
					started = true;
					for (const shard of shards) yield* startShard(shard);
					return yield* Effect.forkDaemon(Effect.never);
				}),
			),
		);
		const start = () => cachedStart;

		const hasError = () =>
			Effect.gen(function* () {
				for (const shard of shards) {
					if (yield* shard.hasError()) return true;
				}
				return false;
			});

		const keyHasError = (key: TKey) => {
			const index = MutableHashMap.get(keyToShard, key);
			if (Option.isNone(index)) return Effect.succeed(false);
			return shards[index.value].hasError();
		};

		return {
			start,
			subscribe,
			unsubscribe,
			hasError,
			keyHasError,
		} satisfies VenueWS<TKey>;
	});
