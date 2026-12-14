//! Port of `binance-depth.test.ts`.

use super::binance_depth::{
	on_depth_update, try_promote_pending_snapshot, BinanceDepthLevel, BinanceDepthSnapshot, BinanceDepthUpdate,
	DepthStep, DepthSyncState,
};
use super::test_support::assert_json_eq;
use crate::js::json::{Object, Value};

fn levels(pairs: &[(&str, &str)]) -> Vec<BinanceDepthLevel> {
	pairs.iter().map(|(price, qty)| ((*price).into(), (*qty).into())).collect()
}

fn book(last_update_id: f64, bids: &[(&str, &str)], asks: &[(&str, &str)]) -> BinanceDepthSnapshot {
	BinanceDepthSnapshot::new("BTCUSDT", last_update_id, levels(bids), levels(asks))
}

fn update(first_update_id: f64, u: f64, b: &[(&str, &str)], a: &[(&str, &str)]) -> BinanceDepthUpdate {
	BinanceDepthUpdate {
		first_update_id,
		u,
		b: levels(b),
		a: levels(a),
	}
}

fn empty_depth_sync_state() -> DepthSyncState {
	DepthSyncState {
		buffered_updates: Vec::new(),
		book: None,
		pending_snapshot: None,
	}
}

/// `{ action, book? }` as the TS `DepthStep`.
fn step_value(step: &DepthStep) -> Value {
	let mut object = Object::new();
	match step {
		DepthStep::Ignore => object.insert("action", Value::from("ignore")),
		DepthStep::Reseed => object.insert("action", Value::from("reseed")),
		DepthStep::Write(book) => {
			object.insert("action", Value::from("write"));
			object.insert("book", book.to_value());
		}
	}
	Value::object(object)
}

// describe("tryPromotePendingSnapshot")

#[test]
fn holds_the_snapshot_until_a_diff_covers_the_next_update_id() {
	let mut state = empty_depth_sync_state();
	state.pending_snapshot = Some(book(100.0, &[("1", "5")], &[("2", "5")]));
	assert_json_eq(&step_value(&try_promote_pending_snapshot(&mut state)), r#"{"action":"ignore"}"#);
	assert!(state.book.is_none());
	assert_eq!(state.pending_snapshot.as_ref().map(|pending| pending.last_update_id), Some(100.0));

	assert_json_eq(
		&step_value(&on_depth_update(&mut state, update(101.0, 102.0, &[("1", "0"), ("3", "1")], &[]))),
		r#"{"action":"write","book":{"s":"BTCUSDT","lastUpdateId":102,"bids":[["3","1"]],"asks":[["2","5"]]}}"#,
	);
	assert!(state.pending_snapshot.is_none());
	assert_eq!(state.buffered_updates, Vec::<BinanceDepthUpdate>::new());
}

#[test]
fn drops_diffs_already_included_in_the_snapshot_and_applies_the_rest() {
	let mut state = empty_depth_sync_state();
	state.buffered_updates.push(update(90.0, 95.0, &[("9", "9")], &[]));
	state.buffered_updates.push(update(100.0, 104.0, &[("1", "2")], &[]));
	state.pending_snapshot = Some(book(100.0, &[("1", "5")], &[("2", "5")]));

	assert_json_eq(
		&step_value(&try_promote_pending_snapshot(&mut state)),
		r#"{"action":"write","book":{"s":"BTCUSDT","lastUpdateId":104,"bids":[["1","2"]],"asks":[["2","5"]]}}"#,
	);
}

#[test]
fn reseeds_when_the_snapshot_is_older_than_the_first_buffered_diff() {
	let mut state = empty_depth_sync_state();
	let stale = update(200.0, 201.0, &[("4", "1")], &[]);
	state.buffered_updates.push(stale.clone());
	state.pending_snapshot = Some(book(100.0, &[], &[]));

	assert_json_eq(&step_value(&try_promote_pending_snapshot(&mut state)), r#"{"action":"reseed"}"#);
	assert_eq!(state.buffered_updates, vec![stale]);
	assert!(state.pending_snapshot.is_none());
	assert!(state.book.is_none());
}

#[test]
fn treats_a_diff_that_starts_at_last_update_id_1_as_the_bridge() {
	let mut state = empty_depth_sync_state();
	state.buffered_updates.push(update(101.0, 101.0, &[("1", "8")], &[]));
	state.pending_snapshot = Some(book(100.0, &[("1", "5")], &[]));

	assert_json_eq(
		&step_value(&try_promote_pending_snapshot(&mut state)),
		r#"{"action":"write","book":{"s":"BTCUSDT","lastUpdateId":101,"bids":[["1","8"]],"asks":[]}}"#,
	);
}

// describe("onDepthUpdate")

#[test]
fn ignores_a_diff_the_book_already_includes() {
	let mut state = empty_depth_sync_state();
	state.book = Some(book(105.0, &[("1", "1")], &[]));

	assert_json_eq(
		&step_value(&on_depth_update(&mut state, update(100.0, 105.0, &[("1", "9")], &[]))),
		r#"{"action":"ignore"}"#,
	);
	assert_json_eq(
		&state.book.as_ref().expect("book").to_value(),
		r#"{"s":"BTCUSDT","lastUpdateId":105,"bids":[["1","1"]],"asks":[]}"#,
	);
}

#[test]
fn merges_a_continuing_diff() {
	let mut state = empty_depth_sync_state();
	state.book = Some(book(105.0, &[("1", "1")], &[("2", "2")]));

	assert_json_eq(
		&step_value(&on_depth_update(&mut state, update(106.0, 108.0, &[], &[("2", "9"), ("4", "1")]))),
		r#"{"action":"write","book":{"s":"BTCUSDT","lastUpdateId":108,"bids":[["1","1"]],"asks":[["2","9"],["4","1"]]}}"#,
	);
}

#[test]
fn clears_the_book_and_keeps_the_gapped_diff_for_the_next_snapshot() {
	let mut state = empty_depth_sync_state();
	state.book = Some(book(105.0, &[("1", "1")], &[]));
	let gap = update(110.0, 111.0, &[("8", "1")], &[]);

	assert_json_eq(&step_value(&on_depth_update(&mut state, gap.clone())), r#"{"action":"reseed"}"#);
	assert!(state.book.is_none());
	assert_eq!(state.buffered_updates, vec![gap]);
}
