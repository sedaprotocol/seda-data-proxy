use std::hash::Hash;

use ahash::HashMap;
use parking_lot::Mutex;

struct FreshnessEntry<V> {
	value: V,
	last_update: f64,
}

/// A push-on-write cache whose reads are gated by freshness. `get` returns
/// a value only when it was written within the supplied staleness window;
/// a stale or absent key returns `None`. It has no waiters and no timeouts.
pub struct FreshnessCache<K, V> {
	entries: Mutex<HashMap<K, FreshnessEntry<V>>>,
}

impl<K: Eq + Hash, V: Clone> Default for FreshnessCache<K, V> {
	fn default() -> Self {
		FreshnessCache {
			entries: Mutex::new(HashMap::default()),
		}
	}
}

impl<K: Eq + Hash, V: Clone> FreshnessCache<K, V> {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn set(&self, key: K, value: V, now: f64) {
		self.set_sync(key, value, now);
	}

	pub fn set_sync(&self, key: K, value: V, now: f64) {
		self.entries.lock().insert(key, FreshnessEntry { value, last_update: now });
	}

	pub fn get(&self, key: &K, stale_after_millis: f64, now: f64) -> Option<V> {
		let entries = self.entries.lock();
		let entry = entries.get(key)?;
		if now - entry.last_update > stale_after_millis {
			return None;
		}
		Some(entry.value.clone())
	}

	pub fn remove(&self, key: &K) {
		self.entries.lock().remove(key);
	}
}

/// `createFreshnessCache()`.
pub fn create_freshness_cache<K: Eq + Hash, V: Clone>() -> FreshnessCache<K, V> {
	FreshnessCache::new()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[derive(Clone, Debug, PartialEq)]
	struct SampleValue {
		id: &'static str,
		n: f64,
	}

	fn btc() -> String {
		"BTC".to_string()
	}

	#[test]
	fn returns_none_for_an_unset_key() {
		let cache = create_freshness_cache::<String, SampleValue>();
		assert!(cache.get(&btc(), 1000.0, 0.0).is_none());
	}

	#[test]
	fn returns_the_value_while_it_is_within_the_staleness_window() {
		let cache = create_freshness_cache::<String, SampleValue>();
		cache.set(btc(), SampleValue { id: "BTC", n: 1.0 }, 1000.0);
		let at_window_edge = cache.get(&btc(), 5000.0, 6000.0);
		assert_eq!(at_window_edge.map(|v| v.n), Some(1.0));
	}

	#[test]
	fn returns_none_once_the_entry_is_older_than_the_staleness_window() {
		let cache = create_freshness_cache::<String, SampleValue>();
		cache.set(btc(), SampleValue { id: "BTC", n: 1.0 }, 1000.0);
		assert!(cache.get(&btc(), 5000.0, 6001.0).is_none());
	}

	#[test]
	fn set_overwrites_the_value_and_refreshes_the_freshness_timestamp() {
		let cache = create_freshness_cache::<String, SampleValue>();
		cache.set(btc(), SampleValue { id: "BTC", n: 1.0 }, 1000.0);
		cache.set(btc(), SampleValue { id: "BTC", n: 2.0 }, 4000.0);
		// Stale against the first write (1000) but fresh against the second (4000).
		assert_eq!(cache.get(&btc(), 2000.0, 5000.0).map(|v| v.n), Some(2.0));
	}

	#[test]
	fn remove_drops_the_entry() {
		let cache = create_freshness_cache::<String, SampleValue>();
		cache.set(btc(), SampleValue { id: "BTC", n: 1.0 }, 1000.0);
		cache.remove(&btc());
		assert!(cache.get(&btc(), 100_000.0, 1000.0).is_none());
	}
}
