use std::future::Future;
use std::hash::Hash;
use std::sync::Arc;

use ahash::HashMap;
use parking_lot::Mutex;
use tokio::task::JoinHandle;

use crate::js::duration::Duration;
use crate::modules::shared::now_millis;

/// Key to "last requested at" timestamp in milliseconds.
pub type LastRequest<K> = Arc<Mutex<HashMap<K, f64>>>;

pub struct ForkIdleCleanupOptions<K, F> {
	pub last_request: LastRequest<K>,
	/// Entries older than this are considered stale and removed.
	pub ttl: Duration,
	/// Cadence at which the cleanup pass runs; the first pass runs after one interval.
	pub interval: Duration,
	/// Called once per stale key. The entry is removed only after this succeeds,
	/// so a failure is retried on the next pass.
	pub on_expire: F,
}

/// Spawns a task that periodically removes idle entries from `last_request`
/// and calls `on_expire` for each removed key.
pub fn fork_idle_cleanup<K, F, Fut>(options: ForkIdleCleanupOptions<K, F>) -> JoinHandle<()>
where
	K: Eq + Hash + Clone + Send + Sync + 'static,
	F: Fn(K) -> Fut + Send + Sync + 'static,
	Fut: Future<Output = Result<(), String>> + Send,
{
	let ForkIdleCleanupOptions {
		last_request,
		ttl,
		interval,
		on_expire,
	} = options;
	let interval = interval.to_std();
	tokio::spawn(async move {
		loop {
			tokio::time::sleep(interval).await;
			let now = now_millis();
			let ttl_ms = ttl.to_millis();
			let stale: Vec<K> = last_request
				.lock()
				.iter()
				.filter(|(_, last)| now - **last > ttl_ms)
				.map(|(key, _)| key.clone())
				.collect();
			for key in stale {
				if let Err(error) = on_expire(key.clone()).await {
					tracing::warn!(error = %error, "idle-cleanup onExpire failed; will retry next pass");
					continue;
				}
				last_request.lock().remove(&key);
			}
		}
	})
}

#[cfg(test)]
mod tests {
	use std::time::Duration as StdDuration;

	use super::*;

	type Expired = Arc<Mutex<Vec<String>>>;

	fn recorder(expired: &Expired) -> impl Fn(String) -> std::future::Ready<Result<(), String>> + Send + Sync + 'static {
		let expired = expired.clone();
		move |key| {
			expired.lock().push(key);
			std::future::ready(Ok(()))
		}
	}

	fn options<F>(last_request: &LastRequest<String>, on_expire: F) -> ForkIdleCleanupOptions<String, F> {
		ForkIdleCleanupOptions {
			last_request: last_request.clone(),
			ttl: Duration::seconds(60.0),
			interval: Duration::seconds(30.0),
			on_expire,
		}
	}

	async fn adjust(secs: u64) {
		tokio::time::sleep(StdDuration::from_secs(secs)).await;
		for _ in 0..10 {
			tokio::task::yield_now().await;
		}
	}

	fn has(last_request: &LastRequest<String>, key: &str) -> bool {
		last_request.lock().contains_key(key)
	}

	#[tokio::test(start_paused = true)]
	async fn removes_an_entry_that_has_been_idle_past_the_ttl_and_calls_on_expire_once() {
		let last_request: LastRequest<String> = Default::default();
		let expired: Expired = Default::default();
		last_request.lock().insert("BTC".into(), now_millis());
		let task = fork_idle_cleanup(options(&last_request, recorder(&expired)));
		adjust(91).await;
		assert!(!has(&last_request, "BTC"));
		assert_eq!(*expired.lock(), vec!["BTC".to_string()]);
		task.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn leaves_a_fresh_entry_alone_within_the_ttl_window() {
		let last_request: LastRequest<String> = Default::default();
		let expired: Expired = Default::default();
		last_request.lock().insert("BTC".into(), now_millis());
		let task = fork_idle_cleanup(options(&last_request, recorder(&expired)));
		adjust(45).await;
		assert!(has(&last_request, "BTC"));
		assert!(expired.lock().is_empty());
		task.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn preserves_an_entry_whose_timestamp_is_refreshed_before_the_next_pass() {
		let last_request: LastRequest<String> = Default::default();
		let expired: Expired = Default::default();
		last_request.lock().insert("BTC".into(), now_millis());
		let task = fork_idle_cleanup(options(&last_request, recorder(&expired)));
		adjust(45).await;
		last_request.lock().insert("BTC".into(), now_millis());
		adjust(45).await;
		assert!(has(&last_request, "BTC"));
		assert!(expired.lock().is_empty());
		task.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn expires_only_the_stale_entries_when_both_ages_are_present_at_start() {
		let last_request: LastRequest<String> = Default::default();
		let expired: Expired = Default::default();
		adjust(100).await;
		let now = now_millis();
		last_request.lock().insert("STALE".into(), now - 90_000.0);
		last_request.lock().insert("FRESH".into(), now - 5_000.0);
		let task = fork_idle_cleanup(options(&last_request, recorder(&expired)));
		adjust(31).await;
		assert!(!has(&last_request, "STALE"));
		assert!(has(&last_request, "FRESH"));
		assert_eq!(*expired.lock(), vec!["STALE".to_string()]);
		task.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn does_not_call_on_expire_while_every_entry_is_still_fresh() {
		let last_request: LastRequest<String> = Default::default();
		let now = now_millis();
		last_request.lock().insert("BTC".into(), now);
		last_request.lock().insert("ETH".into(), now);
		let task = fork_idle_cleanup(options(&last_request, |_key: String| async {
			panic!("onExpire must not be called while entries are fresh")
		}));
		adjust(45).await;
		assert_eq!(last_request.lock().len(), 2);
		assert!(!task.is_finished());
		task.abort();
	}

	#[tokio::test(start_paused = true)]
	async fn retains_an_entry_on_on_expire_failure_and_removes_it_on_the_next_pass() {
		let last_request: LastRequest<String> = Default::default();
		let expired: Expired = Default::default();
		let fail_once = Arc::new(Mutex::new(true));
		adjust(100).await;
		last_request.lock().insert("BTC".into(), now_millis() - 90_000.0);
		let on_expire = {
			let expired = expired.clone();
			let fail_once = fail_once.clone();
			move |key: String| {
				let mut fail = fail_once.lock();
				if *fail {
					*fail = false;
					return std::future::ready(Err("boom".to_string()));
				}
				expired.lock().push(key);
				std::future::ready(Ok(()))
			}
		};
		let task = fork_idle_cleanup(options(&last_request, on_expire));
		adjust(31).await;
		assert!(has(&last_request, "BTC"));
		assert!(expired.lock().is_empty());
		adjust(30).await;
		assert!(!has(&last_request, "BTC"));
		assert_eq!(*expired.lock(), vec!["BTC".to_string()]);
		task.abort();
	}
}
