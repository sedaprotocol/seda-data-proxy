use std::hash::Hash;
use std::sync::Arc;

use ahash::HashMap;
use indexmap::IndexMap;
use parking_lot::Mutex;

use super::now_millis;
use super::venue_ws::{StartHandle, VenueWs};
use crate::js::duration::Duration;

pub type CreateShard<K> = Box<dyn Fn(usize) -> Arc<dyn VenueWs<K>> + Send + Sync>;

pub struct CreateShardedVenueWsParams<K> {
	pub max_keys_per_shard: usize,
	/// Minimum gap between two shard connections opening.
	pub stagger: Duration,
	/// Builds shard `index` (0-based). Called lazily when existing shards are full.
	pub create_shard: CreateShard<K>,
}

struct State<K> {
	shards: Vec<Arc<dyn VenueWs<K>>>,
	shard_sizes: Vec<usize>,
	key_to_shard: HashMap<K, usize>,
	started: Option<StartHandle>,
	next_start_at: f64,
}

/// Spreads keys over several sockets of at most `max_keys_per_shard` keys each.
/// A key stays on its shard until it is unsubscribed; freed slots are reused
/// by later keys. Each shard reconnects on its own, so a drop only affects
/// the keys it carries.
pub struct ShardedVenueWs<K> {
	max_keys_per_shard: usize,
	stagger_ms: f64,
	create_shard: CreateShard<K>,
	state: Mutex<State<K>>,
}

/// `createShardedVenueWS(params)`.
pub fn create_sharded_venue_ws<K>(params: CreateShardedVenueWsParams<K>) -> Arc<ShardedVenueWs<K>>
where
	K: Eq + Hash + Clone + Send + Sync + 'static,
{
	Arc::new(ShardedVenueWs {
		max_keys_per_shard: params.max_keys_per_shard.max(1),
		stagger_ms: params.stagger.to_millis(),
		create_shard: params.create_shard,
		state: Mutex::new(State {
			shards: Vec::new(),
			shard_sizes: Vec::new(),
			key_to_shard: HashMap::default(),
			started: None,
			next_start_at: 0.0,
		}),
	})
}

impl<K> ShardedVenueWs<K>
where
	K: Eq + Hash + Clone + Send + Sync + 'static,
{
	fn start_shard(&self, state: &mut State<K>, shard: Arc<dyn VenueWs<K>>, handle: &StartHandle) {
		let now = now_millis();
		let delay = (state.next_start_at - now).max(0.0);
		state.next_start_at = now + delay + self.stagger_ms;
		let parent = handle.clone();
		let task = tokio::spawn(async move {
			tokio::time::sleep(Duration::millis(delay).to_std()).await;
			parent.push_child(shard.start());
		});
		handle.push_task(task.abort_handle());
	}

	fn shard_with_room(&self, state: &mut State<K>) -> usize {
		if let Some(index) = state.shard_sizes.iter().position(|size| *size < self.max_keys_per_shard) {
			return index;
		}
		let shard = (self.create_shard)(state.shards.len());
		state.shards.push(shard.clone());
		state.shard_sizes.push(0);
		if let Some(handle) = state.started.clone() {
			self.start_shard(state, shard, &handle);
		}
		state.shards.len() - 1
	}
}

impl<K> VenueWs<K> for ShardedVenueWs<K>
where
	K: Eq + Hash + Clone + Send + Sync + 'static,
{
	fn start(&self) -> StartHandle {
		let mut state = self.state.lock();
		if let Some(handle) = &state.started {
			return handle.clone();
		}
		let handle = StartHandle::default();
		state.started = Some(handle.clone());
		for shard in state.shards.clone() {
			self.start_shard(&mut state, shard, &handle);
		}
		handle
	}

	fn subscribe(&self, keys: &[K]) {
		let mut state = self.state.lock();
		let mut by_shard: IndexMap<usize, Vec<K>> = IndexMap::new();
		for key in keys {
			if state.key_to_shard.contains_key(key) {
				continue;
			}
			let index = self.shard_with_room(&mut state);
			state.key_to_shard.insert(key.clone(), index);
			state.shard_sizes[index] += 1;
			by_shard.entry(index).or_default().push(key.clone());
		}
		for (index, group) in by_shard {
			state.shards[index].subscribe(&group);
		}
	}

	fn unsubscribe(&self, keys: &[K]) {
		let mut state = self.state.lock();
		let mut by_shard: IndexMap<usize, Vec<K>> = IndexMap::new();
		for key in keys {
			let Some(index) = state.key_to_shard.remove(key) else {
				continue;
			};
			state.shard_sizes[index] -= 1;
			by_shard.entry(index).or_default().push(key.clone());
		}
		for (index, group) in by_shard {
			state.shards[index].unsubscribe(&group);
		}
	}

	fn has_error(&self) -> bool {
		let shards = self.state.lock().shards.clone();
		shards.iter().any(|shard| shard.has_error())
	}

	fn tracks_key_health(&self) -> bool {
		true
	}

	fn key_has_error(&self, key: &K) -> bool {
		let state = self.state.lock();
		match state.key_to_shard.get(key) {
			None => false,
			Some(index) => state.shards[*index].has_error(),
		}
	}
}
