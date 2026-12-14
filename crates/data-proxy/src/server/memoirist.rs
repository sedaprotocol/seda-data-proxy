//! Port of the Memoirist radix-tree router (memoirist@0.4.0) Elysia uses for
//! dynamic routes. Works on bytes; for matching this is equivalent to the
//! UTF-16 code units JS compares, since both sides use the same encoding.

use std::collections::HashMap;

use indexmap::IndexMap;

use crate::utils::match_route_path::decode_uri_component;

/// Route params in Memoirist's insertion order (innermost param first).
pub type RouteParams = IndexMap<String, String>;

struct Node<T> {
	part: Vec<u8>,
	store: Option<T>,
	inert: Option<HashMap<u8, Node<T>>>,
	params: Option<Box<ParamNode<T>>>,
	wildcard_store: Option<T>,
}

impl<T> Node<T> {
	fn new(part: Vec<u8>) -> Self {
		Node {
			part,
			store: None,
			inert: None,
			params: None,
			wildcard_store: None,
		}
	}
}

struct ParamNode<T> {
	name: String,
	store: Option<T>,
	inert: Option<Box<Node<T>>>,
}

/// Memoirist configured like Elysia's `router.http`: lazy (routes are added
/// on `build`) with `fastDecodeURIComponent` as `onParam`.
pub struct Memoirist<T: Clone> {
	root: HashMap<String, Node<T>>,
	deferred: Vec<(String, String, T)>,
}

impl<T: Clone> Default for Memoirist<T> {
	fn default() -> Self {
		Memoirist {
			root: HashMap::new(),
			deferred: Vec::new(),
		}
	}
}

impl<T: Clone> Memoirist<T> {
	pub fn new() -> Self {
		Self::default()
	}

	/// Lazy `add`: queued until [`Memoirist::build`].
	pub fn add(&mut self, method: &str, path: &str, store: T) {
		self.deferred.push((method.to_string(), path.to_string(), store));
	}

	/// Inserts the queued routes. Fails like Memoirist when two routes use a
	/// different parameter name at the same location.
	pub fn build(&mut self) -> Result<(), String> {
		for (method, path, store) in std::mem::take(&mut self.deferred) {
			self.insert(&method, &path, store, false)?;
		}
		Ok(())
	}

	fn insert(&mut self, method: &str, path: &str, store: T, ignore_error: bool) -> Result<(), String> {
		let path = if path.is_empty() {
			"/".to_string()
		} else if !path.starts_with('/') {
			format!("/{path}")
		} else {
			path.to_string()
		};
		let is_wildcard = path.ends_with('*');

		let optional_params = find_optional_params(&path);
		if !optional_params.is_empty() {
			let original_path = path.replace('?', "");
			self.insert(method, &original_path, store.clone(), ignore_error)?;
			for optional in &optional_params {
				let new_path = path.replacen(optional.as_str(), "", 1);
				self.insert(method, &new_path, store.clone(), true)?;
			}
			return Ok(());
		}

		let path = if is_wildcard { &path[..path.len() - 1] } else { &path[..] };
		let (mut inert_parts, param_parts) = split_params(path);
		if inert_parts.last().is_some_and(|last| last.is_empty()) {
			inert_parts.pop();
		}

		let mut node: &mut Node<T> = self.root.entry(method.to_string()).or_insert_with(|| Node::new(b"/".to_vec()));
		let mut param_parts_index = 0;
		for (i, inert_part) in inert_parts.iter().enumerate() {
			let mut part: Vec<u8> = inert_part.as_bytes().to_vec();
			if i > 0 {
				let param = &param_parts[param_parts_index][1..];
				param_parts_index += 1;
				match &node.params {
					None => {
						node.params = Some(Box::new(ParamNode {
							name: param.to_string(),
							store: None,
							inert: None,
						}))
					}
					Some(existing) if existing.name != param => {
						if ignore_error {
							return Ok(());
						}
						return Err(param_conflict(path, param, &existing.name));
					}
					Some(_) => {}
				}
				let params = node.params.as_mut().expect("params set above");
				if params.inert.is_none() {
					params.inert = Some(Box::new(Node::new(part)));
					node = params.inert.as_mut().expect("inert set above");
					continue;
				}
				node = params.inert.as_mut().expect("inert checked above");
			}

			let mut j = 0;
			loop {
				if j == part.len() {
					if j < node.part.len() {
						let child_part = node.part[j..].to_vec();
						let mut child = std::mem::replace(node, Node::new(part.clone()));
						child.part = child_part;
						let mut inert = HashMap::new();
						inert.insert(child.part[0], child);
						node.inert = Some(inert);
					}
					break;
				}
				if j == node.part.len() {
					let key = part[j];
					let current = node;
					let inert = current.inert.get_or_insert_with(HashMap::new);
					if inert.contains_key(&key) {
						node = inert.get_mut(&key).expect("checked above");
						part = part[j..].to_vec();
						j = 0;
						continue;
					}
					inert.insert(key, Node::new(part[j..].to_vec()));
					node = inert.get_mut(&key).expect("inserted above");
					break;
				}
				if part[j] != node.part[j] {
					let existing_part = node.part[j..].to_vec();
					let new_child = Node::new(part[j..].to_vec());
					let prefix = node.part[..j].to_vec();
					let mut existing = std::mem::replace(node, Node::new(prefix));
					existing.part = existing_part;
					let new_key = new_child.part[0];
					let mut inert = HashMap::new();
					inert.insert(existing.part[0], existing);
					inert.insert(new_key, new_child);
					let current = node;
					current.inert = Some(inert);
					node = current.inert.as_mut().expect("set above").get_mut(&new_key).expect("inserted above");
					break;
				}
				j += 1;
			}
		}

		if param_parts_index < param_parts.len() {
			let name = &param_parts[param_parts_index][1..];
			match &node.params {
				None => {
					node.params = Some(Box::new(ParamNode {
						name: name.to_string(),
						store: None,
						inert: None,
					}))
				}
				Some(existing) if existing.name != name => {
					if ignore_error {
						return Ok(());
					}
					return Err(param_conflict(path, name, &existing.name));
				}
				Some(_) => {}
			}
			let params = node.params.as_mut().expect("params set above");
			if params.store.is_none() {
				params.store = Some(store);
			}
			return Ok(());
		}

		if is_wildcard {
			if node.wildcard_store.is_none() {
				node.wildcard_store = Some(store);
			}
			return Ok(());
		}

		if node.store.is_none() {
			node.store = Some(store);
		}
		Ok(())
	}

	pub fn find(&self, method: &str, url: &str) -> Option<(T, RouteParams)> {
		let root = self.root.get(method)?;
		match_route(url.as_bytes(), root, 0)
	}
}

fn param_conflict(path: &str, param: &str, existing: &str) -> String {
	format!(
		"Cannot create route \"{path}\" with parameter \"{param}\" because a route already exists with a different parameter name (\"{existing}\") in the same location"
	)
}

/// `path.match(/(\/:\w+\?)/g)`.
fn find_optional_params(path: &str) -> Vec<String> {
	let bytes = path.as_bytes();
	let mut found = Vec::new();
	let mut i = 0;
	while i + 1 < bytes.len() {
		if bytes[i] == b'/' && bytes[i + 1] == b':' {
			let mut j = i + 2;
			while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
				j += 1;
			}
			if j > i + 2 && j < bytes.len() && bytes[j] == b'?' {
				found.push(path[i..=j].to_string());
				i = j + 1;
				continue;
			}
		}
		i += 1;
	}
	found
}

fn is_line_terminator(c: char) -> bool {
	matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `path.split(/:.+?(?=\/|$)/)` and `path.match(/:.+?(?=\/|$)/g)`.
fn split_params(path: &str) -> (Vec<String>, Vec<String>) {
	let chars: Vec<(usize, char)> = path.char_indices().collect();
	let mut inert = Vec::new();
	let mut params = Vec::new();
	let mut last = 0;
	let mut k = 0;
	while k < chars.len() {
		if chars[k].1 == ':' {
			let mut end = None;
			let mut m = k + 1;
			while m < chars.len() {
				if is_line_terminator(chars[m].1) {
					break;
				}
				if m + 1 == chars.len() || chars[m + 1].1 == '/' {
					end = Some(m + 1);
					break;
				}
				m += 1;
			}
			if let Some(end) = end {
				let start_byte = chars[k].0;
				let end_byte = chars.get(end).map(|(i, _)| *i).unwrap_or(path.len());
				inert.push(path[last..start_byte].to_string());
				params.push(path[start_byte..end_byte].to_string());
				last = end_byte;
				k = end;
				continue;
			}
		}
		k += 1;
	}
	inert.push(path[last..].to_string());
	(inert, params)
}

/// `fastDecodeURIComponent`; invalid input yields JS `null`, which later
/// stringifies to `"null"`.
fn on_param(value: &str) -> String {
	decode_uri_component(value).unwrap_or_else(|| "null".to_string())
}

fn match_route<T: Clone>(url: &[u8], node: &Node<T>, start_index: usize) -> Option<(T, RouteParams)> {
	let part = &node.part;
	let length = part.len();
	let end_index = start_index + length;
	let url_length = url.len();
	if length > 1 {
		if end_index > url_length {
			return None;
		}
		if part[1..] != url[start_index + 1..end_index] {
			return None;
		}
	}

	if end_index == url_length {
		if let Some(store) = &node.store {
			return Some((store.clone(), RouteParams::new()));
		}
		if let Some(store) = &node.wildcard_store {
			let mut params = RouteParams::new();
			params.insert("*".into(), String::new());
			return Some((store.clone(), params));
		}
		return None;
	}

	if let Some(inert) = &node.inert {
		if let Some(child) = inert.get(&url[end_index]) {
			if let Some(route) = match_route(url, child, end_index) {
				return Some(route);
			}
		}
	}

	if let Some(param_node) = &node.params {
		let slash_index = url[end_index..].iter().position(|&b| b == b'/').map(|i| i + end_index);
		if slash_index != Some(end_index) {
			match slash_index {
				None => {
					if let Some(store) = &param_node.store {
						let mut params = RouteParams::new();
						params.insert(param_node.name.clone(), on_param(&String::from_utf8_lossy(&url[end_index..])));
						return Some((store.clone(), params));
					}
				}
				Some(slash_index) => {
					if let Some(inert) = &param_node.inert {
						if let Some((store, mut params)) = match_route(url, inert, slash_index) {
							params.insert(
								param_node.name.clone(),
								on_param(&String::from_utf8_lossy(&url[end_index..slash_index])),
							);
							return Some((store, params));
						}
					}
				}
			}
		}
	}

	if let Some(store) = &node.wildcard_store {
		let mut params = RouteParams::new();
		params.insert("*".into(), String::from_utf8_lossy(&url[end_index..]).into_owned());
		return Some((store.clone(), params));
	}

	None
}

#[cfg(test)]
mod tests {
	use super::*;

	fn router(routes: &[(&str, &str, u32)]) -> Memoirist<u32> {
		let mut router = Memoirist::new();
		for (method, path, store) in routes {
			router.add(method, path, *store);
		}
		router.build().unwrap();
		router
	}

	fn find(router: &Memoirist<u32>, method: &str, url: &str) -> Option<(u32, Vec<(String, String)>)> {
		router.find(method, url).map(|(store, params)| (store, params.into_iter().collect()))
	}

	fn p(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
		pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
	}

	#[test]
	fn static_beats_param_beats_wildcard_with_backtracking() {
		let r = router(&[("GET", "/a/b", 1), ("GET", "/a/:x", 2), ("GET", "/a/*", 3), ("GET", "/a/:x/c", 4)]);
		assert_eq!(find(&r, "GET", "/a/b"), Some((1, p(&[]))));
		assert_eq!(find(&r, "GET", "/a/z"), Some((2, p(&[("x", "z")]))));
		assert_eq!(find(&r, "GET", "/a/z/c"), Some((4, p(&[("x", "z")]))));
		assert_eq!(find(&r, "GET", "/a/z/d"), Some((3, p(&[("*", "z/d")]))));
		assert_eq!(find(&r, "GET", "/a/"), Some((3, p(&[("*", "")]))));
		assert_eq!(find(&r, "POST", "/a/b"), None);
	}

	#[test]
	fn params_are_decoded_and_wildcards_are_not() {
		let r = router(&[("GET", "/x/:v", 1), ("GET", "/w/*", 2)]);
		assert_eq!(find(&r, "GET", "/x/a%20b"), Some((1, p(&[("v", "a b")]))));
		assert_eq!(find(&r, "GET", "/x/%zz"), Some((1, p(&[("v", "null")]))));
		assert_eq!(find(&r, "GET", "/w/a%20b/c"), Some((2, p(&[("*", "a%20b/c")]))));
		assert_eq!(find(&r, "GET", "/w"), None);
		assert_eq!(find(&r, "GET", "/x/"), None);
	}

	#[test]
	fn nested_params_are_ordered_innermost_first() {
		let r = router(&[("GET", "/jp/:name/:attr", 1)]);
		assert_eq!(find(&r, "GET", "/jp/n/a"), Some((1, p(&[("attr", "a"), ("name", "n")]))));
	}

	#[test]
	fn first_registration_wins() {
		let r = router(&[("GET", "/a/:x", 1), ("GET", "/a/:x", 2)]);
		assert_eq!(find(&r, "GET", "/a/1").map(|r| r.0), Some(1));
	}

	#[test]
	fn optional_params() {
		let r = router(&[("GET", "/a/:b?", 1)]);
		assert_eq!(find(&r, "GET", "/a/1"), Some((1, p(&[("b", "1")]))));
		assert_eq!(find(&r, "GET", "/a"), Some((1, p(&[]))));
	}

	#[test]
	fn conflicting_param_names_fail() {
		let mut r = Memoirist::new();
		r.add("GET", "/a/:x", 1);
		r.add("GET", "/a/:y/b", 2);
		assert_eq!(
			r.build().unwrap_err(),
			"Cannot create route \"/a/:y/b\" with parameter \"y\" because a route already exists with a different parameter name (\"x\") in the same location"
		);
	}

	#[test]
	fn mid_segment_params_and_splits() {
		let r = router(&[("GET", "/ab:c", 1), ("GET", "/abd", 2), ("GET", "/ax", 3)]);
		assert_eq!(find(&r, "GET", "/abd"), Some((2, p(&[]))));
		assert_eq!(find(&r, "GET", "/abzz"), Some((1, p(&[("c", "zz")]))));
		assert_eq!(find(&r, "GET", "/ax"), Some((3, p(&[]))));
		assert_eq!(find(&r, "GET", "/a"), None);
	}

	#[test]
	fn split_params_like_the_regex() {
		assert_eq!(split_params("/a/:b/c/:d"), (vec!["/a/".into(), "/c/".into(), "".into()], vec![":b".into(), ":d".into()]));
		assert_eq!(split_params("/a/:"), (vec!["/a/:".into()], vec![]));
		assert_eq!(split_params("/a/:/b"), (vec!["/a/".into(), "".into()], vec![":/b".into()]));
	}
}
