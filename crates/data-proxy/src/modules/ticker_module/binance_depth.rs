use std::cmp::Ordering;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Weak};

use ahash::HashMap;
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use tokio::task::AbortHandle;

use crate::js::json::{parse, JStr, Object, Value};
use crate::js::number::{is_safe_integer, string_to_number};
use crate::modules::shared::price_cache::PriceCache;
use crate::modules::shared::venue_ws::{InboundFrameAction, ParsedTickerFrames, ParsedTickersFrame, Seed};

pub const BINANCE_DEPTH_SNAPSHOT_URL: &str = "https://api.binance.com/api/v3/depth";
pub const BINANCE_DEPTH_SNAPSHOT_LIMIT: u32 = 5000;
const DEPTH_SNAPSHOT_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// Pair `[price, quantity]`.
pub type BinanceDepthLevel = (JStr, JStr);

fn compare_prices(left: f64, right: f64, descending: bool) -> Ordering {
	// NaN sorts after every number so the order stays total.
	let order = match (left.is_nan(), right.is_nan()) {
		(true, true) => Ordering::Equal,
		(true, false) => Ordering::Greater,
		(false, true) => Ordering::Less,
		(false, false) => left.partial_cmp(&right).unwrap_or(Ordering::Equal),
	};
	if descending {
		order.reverse()
	} else {
		order
	}
}

fn is_zero_qty(qty: &JStr) -> bool {
	string_to_number(&qty.to_lossy()) == 0.0
}

fn level_value(price: JStr, qty: JStr) -> Value {
	Value::array(vec![Value::String(price), Value::String(qty)])
}

/// One side of a book, sorted by price (asks ascending, bids descending) with
/// equal prices kept in arrival order. `levels` are the `[price, qty]` JSON
/// arrays handed out in frames; `prices` caches their numeric prices.
#[derive(Clone, Debug, Default)]
pub struct DepthSide {
	levels: Arc<Vec<Value>>,
	prices: Arc<Vec<f64>>,
}

impl DepthSide {
	fn sorted(mut levels: Vec<BinanceDepthLevel>, descending: bool) -> Self {
		let mut keyed: Vec<(f64, BinanceDepthLevel)> =
			levels.drain(..).map(|level| (string_to_number(&level.0.to_lossy()), level)).collect();
		keyed.sort_by(|left, right| compare_prices(left.0, right.0, descending));
		let prices = keyed.iter().map(|(price, _)| *price).collect();
		let levels = keyed.into_iter().map(|(_, (price, qty))| level_value(price, qty)).collect();
		DepthSide {
			levels: Arc::new(levels),
			prices: Arc::new(prices),
		}
	}

	pub fn len(&self) -> usize {
		self.levels.len()
	}

	pub fn is_empty(&self) -> bool {
		self.levels.is_empty()
	}

	pub fn to_value(&self) -> Value {
		Value::Array(self.levels.clone())
	}

	/// The levels as `(price, qty)` strings.
	pub fn pairs(&self) -> Vec<(String, String)> {
		self.levels
			.iter()
			.map(|level| {
				let pair = level.as_array().expect("depth level");
				(
					pair[0].as_jstr().expect("price").to_lossy().into_owned(),
					pair[1].as_jstr().expect("qty").to_lossy().into_owned(),
				)
			})
			.collect()
	}

	fn price_at(&self, index: usize) -> &JStr {
		self.levels[index].as_array().expect("depth level")[0]
			.as_jstr()
			.expect("price")
	}

	/// Absolute quantity. `"0"` removes the price. New prices go after the
	/// levels with an equal numeric price (append, then stable sort).
	fn merge(&mut self, updates: &[BinanceDepthLevel], descending: bool) {
		for (price, qty) in updates {
			let numeric = string_to_number(&price.to_lossy());
			let lower = self
				.prices
				.partition_point(|existing| compare_prices(*existing, numeric, descending) == Ordering::Less);
			let upper = lower
				+ self.prices[lower..]
					.partition_point(|existing| compare_prices(*existing, numeric, descending) != Ordering::Greater);
			let index = (lower..upper).find(|index| self.price_at(*index) == price);

			if is_zero_qty(qty) {
				if let Some(index) = index {
					Arc::make_mut(&mut self.levels).remove(index);
					Arc::make_mut(&mut self.prices).remove(index);
				}
				continue;
			}
			let level = level_value(price.clone(), qty.clone());
			match index {
				Some(index) => Arc::make_mut(&mut self.levels)[index] = level,
				None => {
					Arc::make_mut(&mut self.levels).insert(upper, level);
					Arc::make_mut(&mut self.prices).insert(upper, numeric);
				}
			}
		}
	}
}

#[derive(Clone, Debug)]
pub struct BinanceDepthSnapshot {
	pub s: String,
	/// Indicates that update ID up to this value is fully synced.
	pub last_update_id: f64,
	pub bids: DepthSide,
	pub asks: DepthSide,
}

impl BinanceDepthSnapshot {
	pub fn new(s: impl Into<String>, last_update_id: f64, bids: Vec<BinanceDepthLevel>, asks: Vec<BinanceDepthLevel>) -> Self {
		BinanceDepthSnapshot {
			s: s.into(),
			last_update_id,
			bids: DepthSide::sorted(bids, true),
			asks: DepthSide::sorted(asks, false),
		}
	}

	/// `{ s, lastUpdateId, bids, asks }`.
	pub fn to_value(&self) -> Value {
		let mut object = Object::with_capacity(4);
		object.insert("s", Value::from(self.s.as_str()));
		object.insert("lastUpdateId", Value::Number(self.last_update_id));
		object.insert("bids", self.bids.to_value());
		object.insert("asks", self.asks.to_value());
		Value::object(object)
	}

	fn merge(&mut self, event: &BinanceDepthUpdate) {
		self.last_update_id = event.u;
		self.bids.merge(&event.b, true);
		self.asks.merge(&event.a, false);
	}
}

#[derive(Clone, Debug, PartialEq)]
pub struct BinanceDepthUpdate {
	/// The first update ID in this event.
	pub first_update_id: f64,
	/// The last update ID in this event.
	pub u: f64,
	/// Bids.
	pub b: Vec<BinanceDepthLevel>,
	/// Asks.
	pub a: Vec<BinanceDepthLevel>,
}

#[derive(Clone, Debug, Default)]
pub struct DepthSyncState {
	/// Synchronized live order book.
	pub book: Option<BinanceDepthSnapshot>,
	/// Updates buffered while the book is not synced (book is `None`).
	pub buffered_updates: Vec<BinanceDepthUpdate>,
	/// Snapshot held until it is promoted to book.
	pub pending_snapshot: Option<BinanceDepthSnapshot>,
}

#[derive(Clone, Debug)]
pub enum DepthStep {
	Ignore,
	Write(BinanceDepthSnapshot),
	Reseed,
}

/// An update continues the book when its range covers `lastUpdateId + 1`.
/// `u <= lastUpdateId` is already included in the snapshot.
fn continues(last_update_id: f64, event: &BinanceDepthUpdate) -> bool {
	event.u > last_update_id && event.first_update_id <= last_update_id + 1.0
}

/// Promotes `pending_snapshot` into `book` when there is an applicable update.
pub fn try_promote_pending_snapshot(state: &mut DepthSyncState) -> DepthStep {
	let Some(pending_last_update_id) = state.pending_snapshot.as_ref().map(|pending| pending.last_update_id) else {
		return DepthStep::Ignore;
	};

	// Binance Spot sends updates in order, and they are stored in arrival order.
	let start_index = state
		.buffered_updates
		.iter()
		.position(|update| update.u > pending_last_update_id)
		.unwrap_or(state.buffered_updates.len());
	let applicable: Vec<BinanceDepthUpdate> = state.buffered_updates.drain(..).skip(start_index).collect();

	// If all buffered events are stale, drop them and wait for new updates.
	if applicable.is_empty() {
		return DepthStep::Ignore;
	}

	let mut next = state.pending_snapshot.take().expect("pending snapshot");
	for (index, event) in applicable.iter().enumerate() {
		if event.u <= next.last_update_id {
			continue;
		}
		if !continues(next.last_update_id, event) {
			state.buffered_updates = applicable[index..].to_vec();
			state.book = None;
			state.pending_snapshot = None;
			return DepthStep::Reseed;
		}
		next.merge(event);
	}
	state.pending_snapshot = None;
	state.book = Some(next.clone());
	DepthStep::Write(next)
}

pub fn on_depth_update(state: &mut DepthSyncState, event: BinanceDepthUpdate) -> DepthStep {
	let Some(book) = state.book.as_mut() else {
		state.buffered_updates.push(event);
		if state.pending_snapshot.is_none() {
			return DepthStep::Ignore;
		}
		return try_promote_pending_snapshot(state);
	};

	// The update event brings nothing new.
	if event.u <= book.last_update_id {
		return DepthStep::Ignore;
	}

	// A gap. Clear the book and reseed.
	if !continues(book.last_update_id, &event) {
		state.buffered_updates = vec![event];
		state.book = None;
		state.pending_snapshot = None;
		return DepthStep::Reseed;
	}

	book.merge(&event);
	DepthStep::Write(book.clone())
}

fn is_update_id(value: Option<&Value>) -> Option<f64> {
	match value {
		Some(Value::Number(n)) if is_safe_integer(*n) => Some(*n),
		_ => None,
	}
}

fn read_level(value: &Value) -> Option<BinanceDepthLevel> {
	let items = value.as_array()?;
	if items.len() < 2 {
		return None;
	}
	Some((items[0].as_jstr()?.clone(), items[1].as_jstr()?.clone()))
}

fn read_side(value: Option<&Value>) -> Option<Vec<BinanceDepthLevel>> {
	value?.as_array()?.iter().map(read_level).collect()
}

pub fn read_depth_book(symbol: &str, value: &Value) -> Option<BinanceDepthSnapshot> {
	let record = match value {
		Value::Object(record) => record,
		_ => return None,
	};
	let last_update_id = is_update_id(record.get("lastUpdateId"))?;
	let bids = read_side(record.get("bids"))?;
	let asks = read_side(record.get("asks"))?;
	Some(BinanceDepthSnapshot::new(
		symbol.to_uppercase(),
		last_update_id,
		bids.into_iter().filter(|level| !is_zero_qty(&level.1)).collect(),
		asks.into_iter().filter(|level| !is_zero_qty(&level.1)).collect(),
	))
}

#[derive(Clone, Debug, PartialEq)]
pub enum DepthUpdateRead {
	/// Not a depth update.
	None,
	Invalid,
	Update { key: String, event: BinanceDepthUpdate },
}

pub fn read_depth_update(payload: &Object, symbol: &str) -> DepthUpdateRead {
	if payload.get("e").and_then(Value::as_str) != Some("depthUpdate") {
		return DepthUpdateRead::None;
	}
	let (Some(first_update_id), Some(u)) = (is_update_id(payload.get("U")), is_update_id(payload.get("u"))) else {
		return DepthUpdateRead::Invalid;
	};
	let (Some(b), Some(a)) = (read_side(payload.get("b")), read_side(payload.get("a"))) else {
		return DepthUpdateRead::Invalid;
	};
	DepthUpdateRead::Update {
		key: symbol.to_uppercase(),
		event: BinanceDepthUpdate {
			first_update_id,
			u,
			b,
			a,
		},
	}
}

fn empty_book(symbol: &str) -> Value {
	BinanceDepthSnapshot::new(symbol.to_uppercase(), 0.0, Vec::new(), Vec::new()).to_value()
}

/// Fetches the REST snapshot body for a symbol. Errors are `String(error)` of the TS error.
pub type DepthSnapshotFetcher = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

/// `GET {BINANCE_DEPTH_SNAPSHOT_URL}?symbol=X&limit=5000`.
pub fn default_depth_snapshot_fetcher() -> DepthSnapshotFetcher {
	let client = crate::services::tls::apply_to_reqwest(reqwest::Client::builder()).build().expect("http client to build");
	Arc::new(move |symbol: String| {
		let client = client.clone();
		Box::pin(async move {
			let mut url = url::Url::parse(BINANCE_DEPTH_SNAPSHOT_URL).expect("valid snapshot URL");
			url.query_pairs_mut()
				.append_pair("symbol", &symbol)
				.append_pair("limit", &BINANCE_DEPTH_SNAPSHOT_LIMIT.to_string());
			let response = client
				.get(url)
				.send()
				.await
				.map_err(|_| "TypeError: fetch failed".to_string())?;
			if !response.status().is_success() {
				return Err(format!("Error: Binance depth snapshot failed: {}", response.status().as_u16()));
			}
			let text = response.text().await.map_err(|_| "TypeError: terminated".to_string())?;
			parse(text.strip_prefix('\u{feff}').unwrap_or(&text)).map_err(|error| error.to_string())
		})
	})
}

struct KeyState {
	/// Distinguishes state objects (the TS compares them by identity).
	id: u64,
	generation: u64,
	sync: DepthSyncState,
}

static NEXT_STATE_ID: AtomicU64 = AtomicU64::new(1);

impl KeyState {
	fn new(generation: u64, buffered_updates: Vec<BinanceDepthUpdate>) -> Self {
		KeyState {
			id: NEXT_STATE_ID.fetch_add(1, AtomicOrdering::Relaxed),
			generation,
			sync: DepthSyncState {
				book: None,
				buffered_updates,
				pending_snapshot: None,
			},
		}
	}
}

/// Seeds depth books from REST and keeps them in sync with `depthUpdate` events.
pub struct DepthSync {
	this: Weak<DepthSync>,
	cache: Arc<PriceCache<String, Value>>,
	fetch: DepthSnapshotFetcher,
	states: Mutex<HashMap<String, KeyState>>,
	tasks: Mutex<HashMap<String, AbortHandle>>,
}

/// `createDepthSync(cache)`.
pub fn create_depth_sync(cache: Arc<PriceCache<String, Value>>, fetch: DepthSnapshotFetcher) -> Arc<DepthSync> {
	Arc::new_cyclic(|this| DepthSync {
		this: this.clone(),
		cache,
		fetch,
		states: Mutex::new(HashMap::default()),
		tasks: Mutex::new(HashMap::default()),
	})
}

impl DepthSync {
	fn fork_loop(&self, key: &str, generation: u64, id: u64) {
		let task = tokio::spawn(snapshot_loop(self.this.clone(), key.to_string(), generation, id));
		let previous = self.tasks.lock().insert(key.to_string(), task.abort_handle());
		if let Some(previous) = previous {
			previous.abort();
		}
	}

	/// Folds a `depthUpdate` payload into the book. `None` when the payload is
	/// not a depth update or the symbol is not tracked.
	pub fn ingest(&self, payload: &Object, symbol: &str) -> Option<ParsedTickerFrames<String, Value>> {
		match read_depth_update(payload, symbol) {
			DepthUpdateRead::None => None,
			DepthUpdateRead::Invalid => {
				let key = symbol.to_uppercase();
				let mut states = self.states.lock();
				let state = states.get_mut(&key)?;
				state.sync = DepthSyncState::default();
				Some(vec![ParsedTickersFrame::with_action(
					key,
					empty_book(symbol),
					InboundFrameAction::Reseed,
				)])
			}
			DepthUpdateRead::Update { key, event } => {
				let mut states = self.states.lock();
				let state = states.get_mut(&key)?;
				let frame = match on_depth_update(&mut state.sync, event) {
					DepthStep::Write(book) => {
						return Some(vec![ParsedTickersFrame::with_action(
							key,
							book.to_value(),
							InboundFrameAction::Write,
						)])
					}
					DepthStep::Reseed => ParsedTickersFrame::with_action(key, empty_book(symbol), InboundFrameAction::Reseed),
					DepthStep::Ignore => ParsedTickersFrame::with_action(key, empty_book(symbol), InboundFrameAction::Ignore),
				};
				Some(vec![frame])
			}
		}
	}
}

/// Fetches a seed snapshot until it is promoted to the live book.
async fn snapshot_loop(sync: Weak<DepthSync>, key: String, generation: u64, id: u64) {
	loop {
		let Some(this) = sync.upgrade() else {
			return;
		};
		{
			let states = this.states.lock();
			match states.get(&key) {
				Some(state) if state.id == id && state.generation == generation => {}
				_ => return,
			}
		}

		let snapshot = match (this.fetch)(key.clone()).await.and_then(|body| {
			read_depth_book(&key, &body).ok_or_else(|| "Error: Binance depth snapshot was invalid".to_string())
		}) {
			Ok(snapshot) => Some(snapshot),
			Err(error) => {
				tracing::warn!(symbol = %key, error = %error, "Binance depth snapshot failed");
				None
			}
		};

		{
			// Check the state again after the async fetch.
			let mut states = this.states.lock();
			let current = match states.get_mut(&key) {
				Some(state) if state.id == id && state.generation == generation => state,
				_ => return,
			};
			if let Some(snapshot) = snapshot {
				current.sync.pending_snapshot = Some(snapshot);
				match try_promote_pending_snapshot(&mut current.sync) {
					DepthStep::Write(book) => {
						this.cache.set_price_sync(key.clone(), book.to_value());
						return;
					}
					DepthStep::Ignore => return,
					DepthStep::Reseed => {}
				}
			}
		}

		drop(this);
		tokio::time::sleep(DEPTH_SNAPSHOT_RETRY).await;
	}
}

impl Seed<String> for DepthSync {
	fn start(&self, keys: &[String]) {
		for key in keys {
			let (generation, id) = {
				let mut states = self.states.lock();
				let generation = states.get(key).map_or(0, |state| state.generation) + 1;
				let state = KeyState::new(generation, Vec::new());
				let id = state.id;
				states.insert(key.clone(), state);
				(generation, id)
			};
			self.cache.delete_cached(key);
			self.fork_loop(key, generation, id);
		}
	}

	fn stop(&self, keys: &[String]) {
		for key in keys {
			let task = self.tasks.lock().remove(key);
			self.states.lock().remove(key);
			self.cache.delete_cached(key);
			if let Some(task) = task {
				task.abort();
			}
		}
	}

	fn restart(&self, keys: &[String]) {
		for key in keys {
			let (generation, id) = {
				let mut states = self.states.lock();
				let previous = states.get(key);
				let generation = previous.map_or(0, |state| state.generation) + 1;
				let buffered = previous.map(|state| state.sync.buffered_updates.clone()).unwrap_or_default();
				let state = KeyState::new(generation, buffered);
				let id = state.id;
				states.insert(key.clone(), state);
				(generation, id)
			};
			self.cache.delete_cached(key);
			tracing::warn!(symbol = %key, "Binance depth book out of sync");
			self.fork_loop(key, generation, id);
		}
	}
}
