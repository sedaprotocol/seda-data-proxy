use std::fmt;
use std::hash::Hash;
use std::sync::Arc;

use ahash::HashMap;
use futures_util::future::{FutureExt, Shared};
use parking_lot::Mutex;
use tokio::sync::oneshot;

use super::now_millis;
use crate::errors::TaggedError;
use crate::js::duration::Duration;
use crate::js::json::Value;

pub const PRICE_WAIT_TIMEOUT_MS: f64 = 3_000.0;

pub fn default_price_cache_ttl() -> Duration {
	Duration::hours(1.0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedToGetPriceError {
	pub error: String,
}

impl fmt::Display for FailedToGetPriceError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(f, "Failed to get price: {}", self.error)
	}
}

impl std::error::Error for FailedToGetPriceError {}

impl TaggedError for FailedToGetPriceError {
	fn tag(&self) -> &'static str {
		"FailedToGetPriceError"
	}

	fn error_response_body(&self) -> Value {
		let mut body = crate::js::json::Object::new();
		body.insert("data_proxy_error", Value::from(self.to_string()));
		body.insert("_tag", Value::from(self.tag()));
		body.insert("status", Value::Number(500.0));
		Value::object(body)
	}
}

/// Produces the value to store from the live cached value, if any, and the incoming one.
pub type PriceCacheApply<V> = Arc<dyn Fn(Option<&V>, V) -> V + Send + Sync>;

#[derive(Clone)]
pub struct PriceCacheOptions<V> {
	/// The timeout for a price wait. Defaults to 3 seconds.
	pub timeout: Option<Duration>,
	pub apply: Option<PriceCacheApply<V>>,
	/// An entry not written for this long is treated as absent and removed.
	/// Defaults to 1 hour; `Duration::Infinity` never expires.
	pub ttl: Option<Duration>,
}

impl<V> Default for PriceCacheOptions<V> {
	fn default() -> Self {
		PriceCacheOptions {
			timeout: None,
			apply: None,
			ttl: None,
		}
	}
}

type WaitResult<V> = Result<V, FailedToGetPriceError>;
type SharedWait<V> = Shared<oneshot::Receiver<WaitResult<V>>>;

/// One pending wait per key, shared by every request asking for it.
struct PriceWaiter<V> {
	resolve: oneshot::Sender<WaitResult<V>>,
	wait: SharedWait<V>,
}

struct CacheEntry<V> {
	value: V,
	updated_at: f64,
}

struct Inner<K, V> {
	entries: HashMap<K, CacheEntry<V>>,
	waiters: HashMap<K, PriceWaiter<V>>,
}

pub struct PriceCache<K, V> {
	inner: Mutex<Inner<K, V>>,
	wait_timeout: std::time::Duration,
	apply: Option<PriceCacheApply<V>>,
	ttl_ms: f64,
}

impl<K, V> PriceCache<K, V>
where
	K: Eq + Hash + Clone + Send + Sync + 'static,
	V: Clone + Send + Sync + 'static,
{
	pub fn new(options: PriceCacheOptions<V>) -> Self {
		PriceCache {
			inner: Mutex::new(Inner {
				entries: HashMap::default(),
				waiters: HashMap::default(),
			}),
			wait_timeout: options.timeout.unwrap_or(Duration::millis(PRICE_WAIT_TIMEOUT_MS)).to_std(),
			apply: options.apply,
			ttl_ms: options.ttl.unwrap_or_else(default_price_cache_ttl).to_millis(),
		}
	}

	fn is_expired(&self, entry: &CacheEntry<V>, now: f64) -> bool {
		now - entry.updated_at > self.ttl_ms
	}

	/// The live entry for `key`, removing it if it has expired.
	fn live_entry<'a>(&self, inner: &'a mut Inner<K, V>, key: &K, now: f64) -> Option<&'a mut CacheEntry<V>> {
		let expired = self.is_expired(inner.entries.get(key)?, now);
		if expired {
			inner.entries.remove(key);
			return None;
		}
		inner.entries.get_mut(key)
	}

	/// WS ingest write.
	pub fn set_price_sync(&self, key: K, price: V) {
		let now = now_millis();
		let mut inner = self.inner.lock();
		let next = match &self.apply {
			None => price,
			Some(apply) => {
				let prev = self.live_entry(&mut inner, &key, now).map(|entry| &entry.value);
				apply(prev, price)
			}
		};
		let waiter = if inner.waiters.is_empty() { None } else { inner.waiters.remove(&key) };
		match waiter {
			None => {
				inner.entries.insert(key, CacheEntry { value: next, updated_at: now });
			}
			Some(waiter) => {
				inner.entries.insert(
					key,
					CacheEntry {
						value: next.clone(),
						updated_at: now,
					},
				);
				drop(inner);
				let _ = waiter.resolve.send(Ok(next));
			}
		}
	}

	/// Overwrites an existing entry without waking waiters. Keeps the entry's
	/// write time, so post-read rewrites do not extend its TTL.
	pub fn replace_cached(&self, key: &K, price: V) {
		let now = now_millis();
		let mut inner = self.inner.lock();
		if let Some(entry) = self.live_entry(&mut inner, key, now) {
			entry.value = price;
		}
	}

	pub fn set_price_to_error(&self, key: &K, error: impl Into<String>) {
		let waiter = self.inner.lock().waiters.remove(key);
		if let Some(waiter) = waiter {
			let _ = waiter.resolve.send(Err(FailedToGetPriceError { error: error.into() }));
		}
	}

	/// The cached value without waiting.
	pub fn get_cached(&self, key: &K) -> Option<V> {
		let now = now_millis();
		let mut inner = self.inner.lock();
		self.live_entry(&mut inner, key, now).map(|entry| entry.value.clone())
	}

	/// The cached value, or the next one written within the wait timeout.
	/// `None` on timeout or error, which also drops the entry and the waiter.
	pub async fn get_or_wait_price(&self, key: &K) -> Option<V> {
		let wait = {
			let now = now_millis();
			let mut inner = self.inner.lock();
			if let Some(entry) = self.live_entry(&mut inner, key, now) {
				return Some(entry.value.clone());
			}
			inner
				.waiters
				.entry(key.clone())
				.or_insert_with(|| {
					let (resolve, wait) = oneshot::channel();
					PriceWaiter {
						resolve,
						wait: wait.shared(),
					}
				})
				.wait
				.clone()
		};
		let outcome = async move {
			match wait.await {
				Ok(result) => result.ok(),
				// The waiter was dropped by `delete_price`; like the orphaned TS
				// promise it never resolves, so the request runs into its timeout.
				Err(_) => std::future::pending().await,
			}
		};
		match tokio::time::timeout(self.wait_timeout, outcome).await {
			Ok(Some(value)) => Some(value),
			_ => {
				self.delete_price(key);
				None
			}
		}
	}

	/// Drops the cached value without resolving any waiters.
	pub fn delete_cached(&self, key: &K) {
		self.inner.lock().entries.remove(key);
	}

	pub fn delete_price(&self, key: &K) {
		let waiter = {
			let mut inner = self.inner.lock();
			inner.entries.remove(key);
			inner.waiters.remove(key)
		};
		drop(waiter);
	}

	pub fn size(&self) -> usize {
		self.inner.lock().entries.len()
	}
}

/// `createPriceCache(options)`.
pub fn create_price_cache<K, V>(options: PriceCacheOptions<V>) -> Arc<PriceCache<K, V>>
where
	K: Eq + Hash + Clone + Send + Sync + 'static,
	V: Clone + Send + Sync + 'static,
{
	Arc::new(PriceCache::new(options))
}

#[cfg(test)]
mod tests {
	use std::time::Duration as StdDuration;

	use super::*;
	use crate::js::json::{parse, Object};
	use crate::js_object;

	fn sample(n: f64, label: &str) -> Value {
		Value::object(js_object! { "tag" => "sample", "n" => n, "label" => label })
	}

	fn n_of(value: &Value) -> f64 {
		value.get("n").and_then(Value::as_f64).unwrap()
	}

	fn merge_apply() -> PriceCacheApply<Value> {
		Arc::new(|prev: Option<&Value>, next: Value| match prev {
			None => next,
			Some(prev) => {
				let mut merged: Object = prev.as_object().unwrap().clone();
				merged.extend_from(next.as_object().unwrap());
				Value::object(merged)
			}
		})
	}

	fn cache() -> Arc<PriceCache<String, Value>> {
		create_price_cache(PriceCacheOptions::default())
	}

	fn with(options: PriceCacheOptions<Value>) -> Arc<PriceCache<String, Value>> {
		create_price_cache(options)
	}

	fn k(s: &str) -> String {
		s.to_string()
	}

	async fn tick() {
		tokio::time::sleep(StdDuration::from_millis(1)).await;
	}

	fn json(value: &Value) -> String {
		crate::js::json::stringify(value)
	}

	// describe("createPriceCache")

	#[tokio::test(start_paused = true)]
	async fn should_set_and_get_a_price() {
		let cache = cache();
		let entry = sample(123.0, "a");
		cache.set_price_sync(k("k1"), entry.clone());
		assert_eq!(json(&cache.get_or_wait_price(&k("k1")).await.unwrap()), json(&entry));
	}

	#[tokio::test(start_paused = true)]
	async fn get_cached_returns_the_stored_value_without_waiting() {
		let cache = cache();
		assert!(cache.get_cached(&k("k")).is_none());
		let entry = sample(1.0, "x");
		cache.set_price_sync(k("k"), entry.clone());
		assert_eq!(json(&cache.get_cached(&k("k")).unwrap()), json(&entry));
	}

	#[tokio::test(start_paused = true)]
	async fn delete_cached_drops_the_stored_value_and_still_resolves_a_later_waiter() {
		let cache = cache();
		cache.set_price_sync(k("k"), sample(1.0, "x"));
		cache.delete_cached(&k("k"));
		assert_eq!(cache.size(), 0);

		let waiter = tokio::spawn({
			let cache = cache.clone();
			async move { cache.get_or_wait_price(&k("k")).await }
		});
		tick().await;
		let next = sample(2.0, "x");
		cache.set_price_sync(k("k"), next.clone());
		assert_eq!(json(&waiter.await.unwrap().unwrap()), json(&next));
	}

	#[tokio::test(start_paused = true)]
	async fn should_resolve_a_waiter_when_set_price_sync_is_called() {
		let cache = cache();
		let entry = sample(500.0, "sync");
		let waiter = tokio::spawn({
			let cache = cache.clone();
			async move { cache.get_or_wait_price(&k("k-sync")).await }
		});
		tick().await;
		cache.set_price_sync(k("k-sync"), entry.clone());
		assert_eq!(json(&waiter.await.unwrap().unwrap()), json(&entry));
	}

	#[tokio::test(start_paused = true)]
	async fn should_resolve_multiple_waiters_when_set_price_sync_is_called() {
		let cache = cache();
		let entry = sample(400.0, "multi");
		let spawn_waiter = || {
			let cache = cache.clone();
			tokio::spawn(async move { cache.get_or_wait_price(&k("k3")).await })
		};
		let a = spawn_waiter();
		let b = spawn_waiter();
		tick().await;
		cache.set_price_sync(k("k3"), entry.clone());
		assert_eq!(json(&a.await.unwrap().unwrap()), json(&entry));
		assert_eq!(json(&b.await.unwrap().unwrap()), json(&entry));
	}

	#[tokio::test(start_paused = true)]
	async fn should_always_return_the_latest_price_when_price_is_updated() {
		let cache = cache();
		cache.set_price_sync(k("k4"), sample(100.0, "first"));
		assert_eq!(n_of(&cache.get_or_wait_price(&k("k4")).await.unwrap()), 100.0);
		cache.set_price_sync(k("k4"), sample(200.0, "second"));
		let latest = cache.get_or_wait_price(&k("k4")).await.unwrap();
		assert_eq!(n_of(&latest), 200.0);
		assert_eq!(latest.get("label").and_then(Value::as_str), Some("second"));
	}

	#[tokio::test(start_paused = true)]
	async fn stores_the_result_of_apply() {
		let cache = with(PriceCacheOptions {
			apply: Some(merge_apply()),
			..Default::default()
		});
		cache.set_price_sync(k("k"), sample(1.0, "first"));
		cache.set_price_sync(k("k"), Value::object(js_object! { "tag" => "sample", "n" => 2.0 }));
		let got = cache.get_or_wait_price(&k("k")).await.unwrap();
		assert_eq!(json(&got), json(&sample(2.0, "first")));
	}

	#[tokio::test(start_paused = true)]
	async fn passes_undefined_to_apply_when_nothing_is_cached() {
		let cache = with(PriceCacheOptions {
			apply: Some(merge_apply()),
			..Default::default()
		});
		let entry = sample(1.0, "only");
		cache.set_price_sync(k("k"), entry.clone());
		assert_eq!(json(&cache.get_or_wait_price(&k("k")).await.unwrap()), json(&entry));
	}

	#[tokio::test(start_paused = true)]
	async fn passes_undefined_to_apply_after_an_entry_is_deleted() {
		let cache = with(PriceCacheOptions {
			apply: Some(merge_apply()),
			..Default::default()
		});
		cache.set_price_sync(k("k"), sample(1.0, "first"));
		cache.delete_price(&k("k"));
		cache.set_price_sync(k("k"), Value::object(js_object! { "tag" => "sample", "n" => 2.0 }));
		let got = cache.get_or_wait_price(&k("k")).await.unwrap();
		assert_eq!(json(&got), r#"{"tag":"sample","n":2}"#);
		assert!(got.get("label").is_none());
	}

	#[tokio::test(start_paused = true)]
	async fn should_keep_different_keys_independent() {
		let cache = cache();
		cache.set_price_sync(k("a"), sample(1.0, "a"));
		cache.set_price_sync(k("b"), sample(2.0, "b"));
		let (a, b) = (k("a"), k("b"));
		let (p1, p2) = tokio::join!(cache.get_or_wait_price(&a), cache.get_or_wait_price(&b));
		assert_eq!(n_of(&p1.unwrap()), 1.0);
		assert_eq!(n_of(&p2.unwrap()), 2.0);
	}

	#[tokio::test(start_paused = true)]
	async fn should_work_with_numeric_keys() {
		let cache: Arc<PriceCache<u64, Value>> = create_price_cache(PriceCacheOptions::default());
		cache.set_price_sync(42, sample(42.0, "id"));
		assert_eq!(n_of(&cache.get_or_wait_price(&42).await.unwrap()), 42.0);
	}

	#[tokio::test(start_paused = true)]
	async fn should_delete_a_price_and_remove_it_from_the_cache() {
		let cache: Arc<PriceCache<u64, Value>> = create_price_cache(PriceCacheOptions {
			timeout: Some(Duration::millis(50.0)),
			..Default::default()
		});
		cache.set_price_sync(1, sample(100.0, "stale"));
		assert_eq!(n_of(&cache.get_or_wait_price(&1).await.unwrap()), 100.0);
		cache.delete_price(&1);
		assert!(cache.get_or_wait_price(&1).await.is_none());
	}

	#[tokio::test(start_paused = true)]
	async fn should_resolve_a_waiter_to_null_when_set_price_to_error_is_called() {
		let cache: Arc<PriceCache<u64, Value>> = create_price_cache(PriceCacheOptions::default());
		let waiter = tokio::spawn({
			let cache = cache.clone();
			async move { cache.get_or_wait_price(&1).await }
		});
		tick().await;
		cache.set_price_to_error(&1, "feed unstable");
		assert!(waiter.await.unwrap().is_none());
	}

	// describe("createPriceCache ttl")

	#[tokio::test(start_paused = true)]
	async fn serves_an_entry_until_the_ttl_elapses_then_removes_it() {
		let cache = with(PriceCacheOptions {
			ttl: Some(Duration::minutes(1.0)),
			timeout: Some(Duration::millis(10.0)),
			..Default::default()
		});
		let entry = sample(1.0, "x");
		cache.set_price_sync(k("k"), entry.clone());
		tokio::time::advance(StdDuration::from_secs(60)).await;
		assert_eq!(json(&cache.get_cached(&k("k")).unwrap()), json(&entry));
		tokio::time::advance(StdDuration::from_millis(1)).await;
		assert!(cache.get_cached(&k("k")).is_none());
		assert_eq!(cache.size(), 0);
	}

	#[tokio::test(start_paused = true)]
	async fn get_or_wait_price_waits_for_a_fresh_value_instead_of_serving_an_expired_one() {
		let cache = with(PriceCacheOptions {
			ttl: Some(Duration::minutes(1.0)),
			..Default::default()
		});
		cache.set_price_sync(k("k"), sample(1.0, "x"));
		tokio::time::advance(StdDuration::from_secs(120)).await;
		let waiter = tokio::spawn({
			let cache = cache.clone();
			async move { cache.get_or_wait_price(&k("k")).await }
		});
		tokio::time::advance(StdDuration::from_millis(1)).await;
		tokio::task::yield_now().await;
		let fresh = sample(2.0, "x");
		cache.set_price_sync(k("k"), fresh.clone());
		assert_eq!(json(&waiter.await.unwrap().unwrap()), json(&fresh));
	}

	#[tokio::test(start_paused = true)]
	async fn a_write_resets_the_ttl() {
		let cache = with(PriceCacheOptions {
			ttl: Some(Duration::minutes(1.0)),
			..Default::default()
		});
		cache.set_price_sync(k("k"), sample(1.0, "x"));
		tokio::time::advance(StdDuration::from_secs(50)).await;
		cache.set_price_sync(k("k"), sample(2.0, "x"));
		tokio::time::advance(StdDuration::from_secs(50)).await;
		assert_eq!(n_of(&cache.get_cached(&k("k")).unwrap()), 2.0);
	}

	#[tokio::test(start_paused = true)]
	async fn replace_cached_does_not_reset_the_ttl() {
		let cache = with(PriceCacheOptions {
			ttl: Some(Duration::minutes(1.0)),
			..Default::default()
		});
		cache.set_price_sync(k("k"), sample(1.0, "x"));
		tokio::time::advance(StdDuration::from_secs(50)).await;
		cache.replace_cached(&k("k"), sample(2.0, "x"));
		tokio::time::advance(StdDuration::from_secs(20)).await;
		assert!(cache.get_cached(&k("k")).is_none());
	}

	#[tokio::test(start_paused = true)]
	async fn passes_undefined_to_apply_once_the_previous_entry_has_expired() {
		let cache = with(PriceCacheOptions {
			ttl: Some(Duration::minutes(1.0)),
			apply: Some(merge_apply()),
			..Default::default()
		});
		cache.set_price_sync(k("k"), sample(1.0, "first"));
		tokio::time::advance(StdDuration::from_secs(120)).await;
		cache.set_price_sync(k("k"), Value::object(js_object! { "tag" => "sample", "n" => 2.0 }));
		assert!(cache.get_cached(&k("k")).unwrap().get("label").is_none());
	}

	#[tokio::test(start_paused = true)]
	async fn never_expires_with_an_infinite_ttl() {
		let cache = with(PriceCacheOptions {
			ttl: Some(Duration::Infinity),
			..Default::default()
		});
		let entry = sample(1.0, "x");
		cache.set_price_sync(k("k"), entry.clone());
		tokio::time::advance(StdDuration::from_secs(365 * 100 * 86_400)).await;
		assert_eq!(json(&cache.get_cached(&k("k")).unwrap()), json(&entry));
		assert_eq!(json(&cache.get_or_wait_price(&k("k")).await.unwrap()), json(&entry));
	}

	#[test]
	fn parses_price_cache_ttl_from_config_including_infinity() {
		use crate::config::price_cache_ttl_config::price_cache_ttl_field;
		use crate::js::schema::{object, safe_parse};
		let schema = object(vec![("priceCacheTtl", price_cache_ttl_field())]);
		let parse_ttl = |input: &str| -> Result<f64, String> {
			let value = parse(input).unwrap();
			let result = safe_parse(&schema, Some(&value)).map_err(|thrown| thrown.0)?;
			let output = result.output.unwrap();
			Ok(Duration::from_json(output.get("priceCacheTtl").unwrap()).unwrap().to_millis())
		};
		assert_eq!(parse_ttl("{}").unwrap(), 3_600_000.0);
		assert_eq!(parse_ttl(r#"{"priceCacheTtl":"5 minutes"}"#).unwrap(), 300_000.0);
		assert_eq!(parse_ttl(r#"{"priceCacheTtl":1000}"#).unwrap(), 1000.0);
		assert_eq!(parse_ttl(r#"{"priceCacheTtl":"infinity"}"#).unwrap(), f64::INFINITY);
		assert!(parse_ttl(r#"{"priceCacheTtl":"forever"}"#).unwrap_err().contains("Invalid priceCacheTtl duration"));
	}

	#[tokio::test(start_paused = true)]
	async fn defaults_to_a_1_hour_ttl() {
		let cache = cache();
		cache.set_price_sync(k("k"), sample(1.0, "x"));
		tokio::time::advance(StdDuration::from_secs(59 * 60)).await;
		assert!(cache.get_cached(&k("k")).is_some());
		tokio::time::advance(StdDuration::from_secs(2 * 60)).await;
		assert!(cache.get_cached(&k("k")).is_none());
	}

	// describe("createPriceCache with LoTech-shaped payloads")

	#[tokio::test(start_paused = true)]
	async fn should_round_trip_string_keyed_lo_tech_price_rows() {
		let cache = cache();
		let entry = parse(
			r#"{"type":"PRICE","symbol":"ETH-USDT","ingress_ts":1000,"publish_ts":null,"transaction_ts":1000,"price":123.45,"spread":0.02}"#,
		)
		.unwrap();
		cache.set_price_sync(k("ETH-USDT"), entry.clone());
		let got = cache.get_or_wait_price(&k("ETH-USDT")).await.unwrap();
		assert_eq!(json(&got), json(&entry));
		assert_eq!(got.get("symbol").and_then(Value::as_str), Some("ETH-USDT"));
	}

	// describe("createPriceCache with Pyth Lazer-shaped payloads")

	#[tokio::test(start_paused = true)]
	async fn should_round_trip_numeric_keyed_parsed_feed_payloads() {
		let cache: Arc<PriceCache<u64, Value>> = create_price_cache(PriceCacheOptions::default());
		let entry = parse(r#"{"price":"100","exponent":18,"feedUpdateTimestamp":1000,"priceFeedId":1}"#).unwrap();
		cache.set_price_sync(1, entry);
		let got = cache.get_or_wait_price(&1).await.unwrap();
		assert_eq!(got.get("price").and_then(Value::as_str), Some("100"));
		assert_eq!(got.get("exponent").and_then(Value::as_f64), Some(18.0));
		assert_eq!(got.get("feedUpdateTimestamp").and_then(Value::as_f64), Some(1000.0));
	}

	// describe("getOrWaitPrice")

	#[tokio::test(start_paused = true)]
	async fn returns_the_cached_value_when_one_is_present() {
		let cache = cache();
		let entry = sample(7.0, "hit");
		cache.set_price_sync(k("k"), entry.clone());
		assert_eq!(json(&cache.get_or_wait_price(&k("k")).await.unwrap()), json(&entry));
	}

	#[tokio::test(start_paused = true)]
	async fn returns_null_when_the_wait_times_out() {
		let cache = with(PriceCacheOptions {
			timeout: Some(Duration::millis(10.0)),
			..Default::default()
		});
		assert!(cache.get_or_wait_price(&k("missing")).await.is_none());
	}

	#[tokio::test(start_paused = true)]
	async fn resolves_to_the_value_when_set_price_sync_arrives_during_the_wait() {
		let cache = cache();
		let entry = sample(9.0, "late");
		let waiter = tokio::spawn({
			let cache = cache.clone();
			async move { cache.get_or_wait_price(&k("k")).await }
		});
		tick().await;
		cache.set_price_sync(k("k"), entry.clone());
		assert_eq!(json(&waiter.await.unwrap().unwrap()), json(&entry));
	}

	#[tokio::test(start_paused = true)]
	async fn returns_null_when_set_price_to_error_arrives_during_the_wait() {
		let cache = cache();
		let waiter = tokio::spawn({
			let cache = cache.clone();
			async move { cache.get_or_wait_price(&k("k")).await }
		});
		tick().await;
		cache.set_price_to_error(&k("k"), "feed unstable");
		assert!(waiter.await.unwrap().is_none());
	}
}
