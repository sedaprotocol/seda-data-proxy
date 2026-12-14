use ahash::HashMap;
use parking_lot::Mutex;

use crate::js::json::Value;

#[derive(Clone, Debug)]
pub struct AssetCacheEntry {
	pub ctx: Value,
	pub last_update: f64,
}

/// `createAssetCache()`: coin to the last `AssetCtx` and when it was written.
#[derive(Default)]
pub struct AssetCache {
	entries: Mutex<HashMap<String, AssetCacheEntry>>,
}

impl AssetCache {
	pub fn new() -> Self {
		Self::default()
	}

	pub fn set(&self, coin: &str, ctx: Value, now: f64) {
		self.set_sync(coin, ctx, now);
	}

	pub fn set_sync(&self, coin: &str, ctx: Value, now: f64) {
		self.entries.lock().insert(coin.to_string(), AssetCacheEntry { ctx, last_update: now });
	}

	pub fn get(&self, coin: &str) -> Option<AssetCacheEntry> {
		self.entries.lock().get(coin).cloned()
	}

	pub fn remove(&self, coin: &str) {
		self.entries.lock().remove(coin);
	}

	pub fn is_fresh(&self, coin: &str, stale_after_millis: f64, now: f64) -> bool {
		match self.entries.lock().get(coin) {
			None => false,
			Some(entry) => now - entry.last_update <= stale_after_millis,
		}
	}
}
