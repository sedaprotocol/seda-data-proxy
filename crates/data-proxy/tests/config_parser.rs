//! Port of `config-parser.test.ts`. `process.env` is replaced by an explicit
//! environment passed to `parse_config`.

use std::collections::HashMap;

use data_proxy::config::config_parser::{parse_config, ParsedConfig, RouteKind, SedaFastConfig, VolmexRouteSource};
use data_proxy::config::lo_tech_module_config::LoTechPriceFeed;
use data_proxy::config::module_config::Module;
use data_proxy::config::multi_endpoint_config::MultiEndpoint;
use data_proxy::config::pyth_lazer_module_config::PythLazerPriceFeed;
use data_proxy::constants::DEFAULT_FAST_ALLOWED_CLIENTS;
use data_proxy::js::json;

fn run(config: &str, env: &[(&str, &str)]) -> Result<ParsedConfig, String> {
	let input = json::parse(config).expect("test config is valid JSON");
	let env: HashMap<String, String> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
	let (result, _, _) = parse_config(&input, &|key| env.get(key).cloned());
	result
}

fn ok(config: &str, env: &[(&str, &str)]) -> ParsedConfig {
	match run(config, env) {
		Ok(parsed) => parsed,
		Err(error) => panic!("expected Ok, got Err({error})"),
	}
}

fn err(config: &str, env: &[(&str, &str)]) -> String {
	match run(config, env) {
		Ok(_) => panic!("expected Err, got Ok"),
		Err(error) => error,
	}
}

fn first_module(parsed: &ParsedConfig) -> &Module {
	&parsed.config.modules[0]
}

#[test]
fn route_parameters_are_used_in_the_url() {
	ok(
		r#"{
			"fastOnly": false,
			"routes": [{
				"path": "/:coinA/:coinB",
				"upstreamUrl": "aaaaaa.com?myCoin={:coinA}&coinYo={:coinA}",
				"jsonPath": "$.coin[0].{:coinB}"
			}]
		}"#,
		&[],
	);
}

#[test]
fn route_headers_resolve_env_variables() {
	let parsed = ok(
		r#"{
			"fastOnly": false,
			"routes": [{
				"path": "/:coinA/:coinB",
				"upstreamUrl": "aaaaaa.com?myCoin={:coinA}&coinYo={:coinA}",
				"jsonPath": "$.coin[0].{:coinB}",
				"headers": { "x-secret": "api_key_{$MY_SECRET}" }
			}]
		}"#,
		&[("MY_SECRET", "shhh")],
	);
	let headers: Vec<(&str, &str)> =
		parsed.config.routes[0].base.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
	assert_eq!(headers, vec![("x-secret", "api_key_shhh")]);
}

#[test]
fn errors_when_header_uses_path_arg_not_in_path() {
	assert_eq!(
		err(
			r#"{
				"routes": [{
					"path": "/:coinA/:coinB",
					"upstreamUrl": "aaaaaa.com?myCoin={:coinA}&coinYo={:coinA}",
					"jsonPath": "$.coin[0].{:coinB}",
					"headers": { "x-secret": "{:ccccc}" }
				}]
			}"#,
			&[],
		),
		"Header x-secret requires :ccccc, but it is not provided in the route /:coinA/:coinB"
	);
}

#[test]
fn upstream_url_env_variables_must_exist() {
	assert_eq!(
		err(
			r#"{
				"routes": [{
					"path": "/:coinA/:coinB",
					"upstreamUrl": "aaaaaa.com?myCoin={:coinA}&key={$MY_SECRET}",
					"jsonPath": "$.coin[0].{:coinB}"
				}]
			}"#,
			&[],
		),
		"Upstream URL aaaaaa.com?myCoin={:coinA}&key={$MY_SECRET} requires MY_SECRET, but it is not provided as an environment variable"
	);

	ok(
		r#"{
			"fastOnly": false,
			"routes": [{
				"path": "/:coinA/:coinB",
				"upstreamUrl": "aaaaaa.com?myCoin={:coinA}&key={$MY_SECRET}",
				"jsonPath": "$.coin[0].{:coinB}"
			}]
		}"#,
		&[("MY_SECRET", "shhhh")],
	);
}

#[test]
fn header_env_variables_must_exist() {
	assert_eq!(
		err(
			r#"{
				"routes": [{
					"path": "/:coinA/:coinB",
					"upstreamUrl": "aaaaaa.com?myCoin={:coinA}&coinYo={:coinA}",
					"jsonPath": "$.coin[0].{:coinB}",
					"headers": { "x-secret": "{$NO_SECRET}" }
				}]
			}"#,
			&[],
		),
		"Header x-secret requires NO_SECRET, but it is not provided as an environment variable"
	);
}

#[test]
fn wildcard_in_upstream_url_requires_wildcard_path() {
	assert_eq!(
		err(r#"{ "routes": [{ "path": "/:coinA/:coinB", "upstreamUrl": "aaaaaa.com/{*}" }] }"#, &[]),
		"Upstream URL aaaaaa.com/{*} uses {*}, but path does not end with * (/:coinA/:coinB)"
	);
}

#[test]
fn wildcard_must_end_the_upstream_url() {
	assert_eq!(
		err(r#"{ "routes": [{ "path": "/:coinA/:coinB", "upstreamUrl": "aaaaaa.com/{*}/something" }] }"#, &[]),
		"Upstream URL aaaaaa.com/{*}/something uses {*}, but it is not at the end of the URL"
	);
}

#[test]
fn allows_wildcard_paths() {
	ok(r#"{ "fastOnly": false, "routes": [{ "path": "/:coinA/*", "upstreamUrl": "aaaaaa.com/{*}" }] }"#, &[]);
}

#[test]
fn status_endpoint_root_cannot_equal_route_group() {
	let error = err(r#"{ "statusEndpoints": { "root": "proxy" }, "routes": [] }"#, &[]);
	assert!(error.contains("cannot be the same"), "{error}");
}

#[test]
fn options_method_is_reserved() {
	for method in [r#""OPTIONS""#, r#"["OPTIONS", "GET"]"#] {
		let error = err(
			&format!(r#"{{ "routes": [{{ "method": {method}, "path": "/:coinA/*", "upstreamUrl": "aaaaaa.com/{{*}}" }}] }}"#),
			&[],
		);
		assert!(error.contains("OPTIONS method is reserved"), "{method}: {error}");
	}
}

mod module_validation {
	use super::*;

	const PYTH: &str = r#"{
		"routes": [],
		"modules": [{
			"type": "pyth-lazer",
			"name": "pyth",
			"pythLazerApiKeyEnvKey": "PYTH_API_KEY",
			"priceFeedIds": [{ "name": "BTC/USD", "id": 1 }]
		}]
	}"#;

	fn with_fast_only_false(config: &str) -> String {
		config.replacen('{', r#"{ "fastOnly": false,"#, 1)
	}

	#[test]
	fn rejects_pyth_lazer_without_api_key() {
		assert_eq!(err(PYTH, &[]), "Module pyth-lazer requires PYTH_API_KEY to be set");
	}

	#[test]
	fn resolves_pyth_lazer_with_api_key() {
		let parsed = ok(&with_fast_only_false(PYTH), &[("PYTH_API_KEY", "pyth-secret")]);
		let Module::PythLazer(module) = first_module(&parsed) else {
			panic!("expected pyth-lazer, got {}", first_module(&parsed).type_name());
		};
		assert_eq!(module.pyth_lazer_api_key, "pyth-secret");
	}

	#[test]
	fn rejects_pyth_lazer_with_empty_price_feed_ids() {
		let error = err(
			r#"{
				"routes": [],
				"modules": [{ "type": "pyth-lazer", "name": "pyth", "pythLazerApiKeyEnvKey": "PYTH_API_KEY", "priceFeedIds": [] }]
			}"#,
			&[("PYTH_API_KEY", "pyth-secret")],
		);
		assert!(error.contains("at least one feed"), "{error}");
	}

	#[test]
	fn defaults_pyth_lazer_price_feed_ids() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"routes": [],
				"modules": [{ "type": "pyth-lazer", "name": "pyth", "pythLazerApiKeyEnvKey": "PYTH_API_KEY" }]
			}"#,
			&[("PYTH_API_KEY", "pyth-secret")],
		);
		let Module::PythLazer(module) = first_module(&parsed) else {
			panic!("expected pyth-lazer");
		};
		assert_eq!(
			module.price_feed_ids,
			vec![PythLazerPriceFeed {
				name: "BTC/USD".into(),
				id: 1,
				channel: "fixed_rate@200ms".into(),
			}]
		);
	}

	#[test]
	fn rejects_pyth_lazer_with_non_u32_price_feed_id() {
		let error = err(
			r#"{
				"routes": [],
				"modules": [{
					"type": "pyth-lazer",
					"name": "pyth",
					"pythLazerApiKeyEnvKey": "PYTH_API_KEY",
					"priceFeedIds": [{ "name": "BAD/USD", "id": -1 }]
				}]
			}"#,
			&[("PYTH_API_KEY", "pyth-secret")],
		);
		assert!(error.contains("u32"), "{error}");
	}

	const DXFEED_AUTH: &str = r#"{
		"routes": [],
		"modules": [{
			"type": "dxfeed",
			"name": "dxfeed-auth",
			"webSocketUrl": "wss://demo.dxfeed.com/webservice/cometd",
			"subscriptions": [{ "symbol": "AEX.IND:TEI", "type": "Quote" }],
			"dxfeedAuthTokenEnvKey": "DXFEED_TOKEN"
		}]
	}"#;

	#[test]
	fn resolves_dxfeed_without_auth_token_env_key() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"routes": [],
				"modules": [{
					"type": "dxfeed",
					"name": "dxfeed-demo",
					"webSocketUrl": "wss://demo.dxfeed.com/webservice/cometd",
					"subscriptions": [{ "symbol": "AEX.IND:TEI", "type": "Quote" }]
				}]
			}"#,
			&[],
		);
		let Module::DxFeed(module) = first_module(&parsed) else {
			panic!("expected dxfeed");
		};
		assert!(module.dxfeed_auth_token.is_none());
		assert_eq!(module.price_wait_timeout.to_millis(), 3_000.0);
		assert_eq!(module.keepalive_interval.to_millis(), 30_000.0);
		assert_eq!(module.price_cache_ttl.to_millis(), 3_600_000.0);
	}

	#[test]
	fn accepts_dxfeed_duration_overrides() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"routes": [],
				"modules": [{
					"type": "dxfeed",
					"name": "dxfeed-demo",
					"webSocketUrl": "wss://demo.dxfeed.com/webservice/cometd",
					"priceWaitTimeout": "10 seconds",
					"priceCacheTtl": "5 minutes",
					"keepaliveInterval": "15 seconds"
				}]
			}"#,
			&[],
		);
		let Module::DxFeed(module) = first_module(&parsed) else {
			panic!("expected dxfeed");
		};
		assert_eq!(module.price_wait_timeout.to_millis(), 10_000.0);
		assert_eq!(module.price_cache_ttl.to_millis(), 300_000.0);
		assert_eq!(module.keepalive_interval.to_millis(), 15_000.0);
	}

	#[test]
	fn rejects_dxfeed_with_unset_auth_token() {
		assert_eq!(err(DXFEED_AUTH, &[]), "Module dxfeed requires DXFEED_TOKEN to be set");
	}

	#[test]
	fn resolves_dxfeed_with_auth_token() {
		let parsed = ok(&with_fast_only_false(DXFEED_AUTH), &[("DXFEED_TOKEN", "dxfeed-secret")]);
		let Module::DxFeed(module) = first_module(&parsed) else {
			panic!("expected dxfeed");
		};
		assert_eq!(module.dxfeed_auth_token.as_deref(), Some("dxfeed-secret"));
	}

	const LO_TECH: &str = r#"{
		"routes": [],
		"modules": [{
			"type": "lo-tech",
			"name": "lotech",
			"baseUrl": "wss://data.lo.tech/ws/v1",
			"loTechApiKeyEnvKey": "LOTECH_API_KEY",
			"priceFeeds": [{ "symbol": "NVDA", "exchange": "us_equities", "dataType": "PRICE" }]
		}]
	}"#;

	fn lo_tech_feed(symbol: &str, exchange: &str) -> LoTechPriceFeed {
		LoTechPriceFeed {
			symbol: symbol.into(),
			exchange: exchange.into(),
			data_type: "PRICE".into(),
		}
	}

	#[test]
	fn rejects_lo_tech_without_api_key() {
		assert_eq!(err(LO_TECH, &[]), "Module lo-tech requires LOTECH_API_KEY to be set");
	}

	#[test]
	fn resolves_lo_tech_with_api_key() {
		let parsed = ok(&with_fast_only_false(LO_TECH), &[("LOTECH_API_KEY", "lo-tech-secret")]);
		let Module::LoTech(module) = first_module(&parsed) else {
			panic!("expected lo-tech");
		};
		assert_eq!(module.lo_tech_api_key, "lo-tech-secret");
		assert_eq!(module.price_feeds[0].exchange, "us_equities");
		assert_eq!(module.supported_exchanges, vec!["us_equities", "futures", "compute_index"]);
	}

	#[test]
	fn rejects_lo_tech_with_unsupported_exchange() {
		assert_eq!(
			err(
				r#"{
					"routes": [],
					"modules": [{
						"type": "lo-tech",
						"name": "lotech",
						"baseUrl": "wss://data.lo.tech/ws/v1",
						"loTechApiKeyEnvKey": "LOTECH_API_KEY",
						"priceFeeds": [{ "symbol": "BTC-USDT:SPOT", "exchange": "binance", "dataType": "PRICE" }]
					}]
				}"#,
				&[("LOTECH_API_KEY", "lo-tech-secret")],
			),
			r#"Unsupported LO:TECH exchange "binance". Supported exchanges: us_equities, futures, compute_index"#
		);
	}

	#[test]
	fn resolves_per_feed_lo_tech_exchanges() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"routes": [],
				"modules": [{
					"type": "lo-tech",
					"name": "lotech",
					"baseUrl": "wss://data.lo.tech/ws/v1",
					"loTechApiKeyEnvKey": "LOTECH_API_KEY",
					"priceFeeds": [
						{ "symbol": "NVDA", "exchange": "us_equities", "dataType": "PRICE" },
						{ "symbol": "BTC-USDT:SPOT", "exchange": "futures", "dataType": "PRICE" }
					]
				}]
			}"#,
			&[("LOTECH_API_KEY", "lo-tech-secret")],
		);
		let Module::LoTech(module) = first_module(&parsed) else {
			panic!("expected lo-tech");
		};
		assert_eq!(
			module.price_feeds,
			vec![lo_tech_feed("NVDA", "us_equities"), lo_tech_feed("BTC-USDT:SPOT", "futures")]
		);
	}

	#[test]
	fn rejects_lo_tech_feed_without_exchange() {
		assert_eq!(
			err(
				r#"{
					"routes": [],
					"modules": [{
						"type": "lo-tech",
						"name": "lotech",
						"baseUrl": "wss://data.lo.tech/ws/v1",
						"loTechApiKeyEnvKey": "LOTECH_API_KEY",
						"priceFeeds": [{ "symbol": "NVDA", "dataType": "PRICE" }]
					}]
				}"#,
				&[("LOTECH_API_KEY", "lo-tech-secret")],
			),
			r#".modules.0.priceFeeds.0.exchange: Invalid key: Expected "exchange" but received undefined"#
		);
	}

	const VOLMEX: &str = r#"{
		"routes": [],
		"modules": [{ "type": "volmex", "name": "volmex", "volmexApiKeyEnvKey": "VOLMEX_API_KEY" }]
	}"#;

	#[test]
	fn rejects_volmex_without_api_key() {
		assert_eq!(err(VOLMEX, &[]), "Module volmex requires VOLMEX_API_KEY to be set");
	}

	#[test]
	fn resolves_volmex_with_api_key() {
		let parsed = ok(&with_fast_only_false(VOLMEX), &[("VOLMEX_API_KEY", "volmex-api-key")]);
		let Module::Volmex(module) = first_module(&parsed) else {
			panic!("expected volmex");
		};
		assert_eq!(module.volmex_api_key, "volmex-api-key");
	}

	#[test]
	fn accepts_volmex_rest_route_with_upstream_path() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"routes": [{
					"type": "volmex",
					"moduleName": "volmex",
					"source": "rest",
					"path": "/history",
					"upstreamPath": "/public/history"
				}],
				"modules": [{
					"type": "volmex",
					"name": "volmex",
					"volmexApiKeyEnvKey": "VOLMEX_API_KEY",
					"wsBaseUrl": "wss://ws.volmex.finance",
					"restBaseUrl": "https://www.volmex.finance"
				}]
			}"#,
			&[("VOLMEX_API_KEY", "volmex-api-key")],
		);
		let route = &parsed.config.routes[0];
		assert_eq!(route.type_name(), "volmex");
		assert_eq!(
			route.kind,
			RouteKind::Volmex(VolmexRouteSource::Rest {
				upstream_path: "/public/history".into(),
			})
		);
		let Module::Volmex(module) = first_module(&parsed) else {
			panic!("expected volmex");
		};
		assert_eq!(module.ws_base_url, "wss://ws.volmex.finance");
		assert_eq!(module.rest_base_url, "https://www.volmex.finance");
	}

	const PM_INSIGHTS: &str = r#"{
		"routes": [],
		"modules": [{
			"type": "pm-insights",
			"name": "pm-insights",
			"emailEnvKey": "PM_INSIGHTS_EMAIL",
			"passwordEnvKey": "PM_INSIGHTS_PASSWORD"
		}]
	}"#;

	#[test]
	fn rejects_pm_insights_without_email() {
		assert_eq!(
			err(PM_INSIGHTS, &[("PM_INSIGHTS_PASSWORD", "pw")]),
			"Module pm-insights requires PM_INSIGHTS_EMAIL to be set"
		);
	}

	#[test]
	fn rejects_pm_insights_without_password() {
		assert_eq!(
			err(PM_INSIGHTS, &[("PM_INSIGHTS_EMAIL", "user@example.com")]),
			"Module pm-insights requires PM_INSIGHTS_PASSWORD to be set"
		);
	}

	#[test]
	fn resolves_pm_insights_and_tracks_secrets() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"routes": [],
				"modules": [{
					"type": "pm-insights",
					"name": "pm-insights",
					"emailEnvKey": "PM_INSIGHTS_EMAIL",
					"passwordEnvKey": "PM_INSIGHTS_PASSWORD",
					"tokenRefreshIntervalMinutes": 45
				}]
			}"#,
			&[("PM_INSIGHTS_EMAIL", "user@example.com"), ("PM_INSIGHTS_PASSWORD", "secret-password")],
		);
		let Module::PmInsights(module) = first_module(&parsed) else {
			panic!("expected pm-insights");
		};
		assert_eq!(module.email, "user@example.com");
		assert_eq!(module.password, "secret-password");
		assert_eq!(module.token_refresh_interval_minutes, 45.0);
		assert!(parsed.env_secrets.contains("user@example.com"));
		assert!(parsed.env_secrets.contains("secret-password"));
	}

	const CHAINLINK: &str = r#"{
		"routes": [],
		"modules": [{
			"type": "chainlink-streams",
			"name": "chainlink",
			"chainlinkKeyEnvKey": "CHAINLINK_KEY",
			"chainlinkApiSecretEnvKey": "CHAINLINK_SECRET",
			"baseUrl": "https://api.chainlink.example"
		}]
	}"#;

	#[test]
	fn rejects_chainlink_streams_with_missing_env_var() {
		let cases: [(&[(&str, &str)], &str); 2] = [
			(&[("CHAINLINK_SECRET", "secret")], "Module chainlink-streams requires CHAINLINK_KEY to be set"),
			(&[("CHAINLINK_KEY", "key")], "Module chainlink-streams requires CHAINLINK_SECRET to be set"),
		];
		for (env, expected) in cases {
			assert_eq!(err(CHAINLINK, env), expected);
		}
	}

	#[test]
	fn resolves_chainlink_streams_and_tracks_secrets() {
		let parsed = ok(&with_fast_only_false(CHAINLINK), &[("CHAINLINK_KEY", "key"), ("CHAINLINK_SECRET", "secret")]);
		let Module::ChainlinkStreams(module) = first_module(&parsed) else {
			panic!("expected chainlink-streams");
		};
		assert_eq!(module.chainlink_key, "key");
		assert_eq!(module.chainlink_api_secret, "secret");
		assert!(parsed.env_secrets.contains("key"));
		assert!(parsed.env_secrets.contains("secret"));
	}

	const HYDROMANCER: &str = r#"{
		"routes": [],
		"modules": [{
			"type": "hydromancer",
			"name": "hydromancer",
			"wsUrl": "wss://api.hydromancer.xyz/ws",
			"restBaseUrl": "https://api.hydromancer.xyz",
			"hydromancerApiKeyEnvKey": "HYDROMANCER_API_KEY"
		}]
	}"#;

	#[test]
	fn rejects_hydromancer_without_api_key() {
		assert_eq!(err(HYDROMANCER, &[]), "Module hydromancer requires HYDROMANCER_API_KEY to be set");
	}

	#[test]
	fn resolves_hydromancer_and_tracks_secret() {
		let parsed = ok(&with_fast_only_false(HYDROMANCER), &[("HYDROMANCER_API_KEY", "hydromancer-secret")]);
		let Module::Hydromancer(module) = first_module(&parsed) else {
			panic!("expected hydromancer");
		};
		assert_eq!(module.hydromancer_api_key, "hydromancer-secret");
		assert_eq!(module.rest_retry_base_delay.to_millis(), 200.0);
		assert!(parsed.env_secrets.contains("hydromancer-secret"));
	}

	#[test]
	fn defaults_okx_to_production_public_ticker_ws() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"modules": [{ "name": "okx", "type": "okx" }],
				"routes": [{ "type": "okx", "moduleName": "okx", "path": "/okx/:symbols", "fetchFromModule": "{:symbols}" }]
			}"#,
			&[],
		);
		let Module::Okx(module) = first_module(&parsed) else {
			panic!("expected okx");
		};
		assert_eq!(module.base.ws_url, "wss://ws.okx.com/ws/v5/public");
	}

	fn ticker_config(module: &str, extra: &str) -> String {
		format!(
			r#"{{
				"fastOnly": false,
				"modules": [{{ "name": "{module}", "type": "{module}"{extra} }}],
				"routes": [{{ "type": "{module}", "moduleName": "{module}", "path": "/{module}/:symbols", "fetchFromModule": "{{:symbols}}" }}]
			}}"#
		)
	}

	#[test]
	fn defaults_lighter_to_a_burst_cap_and_others_to_none() {
		let parsed = ok(&ticker_config("lighter", ""), &[]);
		let Module::Lighter(module) = first_module(&parsed) else {
			panic!("expected lighter");
		};
		assert_eq!(module.base.max_messages, 180.0);
		assert_eq!(module.base.max_burst, Some(20.0));
		assert_eq!(module.base.max_burst_window.map(|d| d.to_millis()), Some(1000.0));

		let parsed = ok(&ticker_config("okx", ""), &[]);
		let Module::Okx(module) = first_module(&parsed) else {
			panic!("expected okx");
		};
		assert_eq!(module.base.max_burst, None);
		assert_eq!(module.base.max_burst_window, None);
	}

	#[test]
	fn accepts_a_configured_burst_on_any_ticker_module() {
		let parsed = ok(&ticker_config("bybit", r#", "maxBurst": 3, "maxBurstWindow": 250"#), &[]);
		let Module::Bybit(module) = first_module(&parsed) else {
			panic!("expected bybit");
		};
		assert_eq!(module.base.max_burst, Some(3.0));
		assert_eq!(module.base.max_burst_window.map(|d| d.to_millis()), Some(250.0));
	}

	#[test]
	fn rejects_an_invalid_burst() {
		assert!(err(&ticker_config("lighter", r#", "maxBurst": 0"#), &[]).contains("maxBurst must be at least 1"));
		assert!(err(&ticker_config("lighter", r#", "maxBurstWindow": "soon""#), &[])
			.contains("Invalid maxBurstWindow duration"));
	}

	#[test]
	fn rejects_duplicate_module_names() {
		assert_eq!(
			err(
				r#"{
					"modules": [
						{ "name": "lighter_dup", "type": "lighter", "streamType": "ticker" },
						{ "name": "lighter_dup", "type": "lighter", "streamType": "order_book" },
						{ "name": "lighter_dup", "type": "lighter", "streamType": "trade" }
					],
					"routes": [{
						"type": "lighter",
						"moduleName": "lighter_dup",
						"path": "/lighter/ticker/:markets",
						"fetchFromModule": "{:markets}"
					}]
				}"#,
				&[],
			),
			r#"Duplicate module name "lighter_dup""#
		);
	}

	#[test]
	fn allows_routes_to_share_a_module_name() {
		ok(
			r#"{
				"fastOnly": false,
				"modules": [{ "name": "lighter", "type": "lighter" }],
				"routes": [
					{ "type": "lighter", "moduleName": "lighter", "path": "/lighter/ticker/:markets", "fetchFromModule": "{:markets}" },
					{ "type": "lighter", "moduleName": "lighter", "path": "/lighter/trade/:markets", "fetchFromModule": "{:markets}" }
				]
			}"#,
			&[],
		);
	}
}

mod unknown_properties {
	use super::*;

	#[test]
	fn at_the_root() {
		let error = err(r#"{ "notRealAttribute": "unknown", "routes": [] }"#, &[]);
		assert!(error.contains(".notRealAttribute: Unknown attribute"), "{error}");
	}

	#[test]
	fn in_a_route() {
		let error = err(
			r#"{
				"routes": [{
					"notRealAttribute": "unknown",
					"path": "/:coinA/:coinB",
					"upstreamUrl": "aaaaaa.com?myCoin={:coinA}&coinYo={:coinA}",
					"jsonPath": "$.coin[0].{:coinB}"
				}]
			}"#,
			&[],
		);
		assert!(
			error.contains(r#".routes.0.notRealAttribute: Invalid key: Expected never but received "notRealAttribute""#),
			"{error}"
		);
	}

	#[test]
	fn in_a_status_endpoint() {
		let error =
			err(r#"{ "routes": [], "statusEndpoints": { "root": "health", "notRealAttribute": "unknown" } }"#, &[]);
		assert!(error.contains(".statusEndpoints.notRealAttribute: Unknown attribute"), "{error}");
	}

	#[test]
	fn defaults_max_unhealthy_to_unset_and_rejects_negative() {
		let parsed = ok(r#"{ "routes": [], "statusEndpoints": { "root": "health" } }"#, &[]);
		assert!(parsed.config.status_endpoints.max_unhealthy.is_none());

		let error = err(r#"{ "routes": [], "statusEndpoints": { "root": "health", "maxUnhealthy": -1 } }"#, &[]);
		assert!(error.contains("maxUnhealthy must be at least 0"), "{error}");
	}

	#[test]
	fn in_a_status_api_key() {
		let error = err(
			r#"{
				"routes": [],
				"statusEndpoints": {
					"root": "health",
					"apiKey": { "header": "x-api-key", "secret": "secret", "notRealAttribute": "unknown" }
				}
			}"#,
			&[],
		);
		assert!(error.contains(".statusEndpoints.apiKey.notRealAttribute: Unknown attribute"), "{error}");
	}
}

mod multi_endpoint {
	use super::*;

	#[test]
	fn accepts_an_enabled_multi_endpoint() {
		let parsed = ok(
			r#"{
				"fastOnly": false,
				"modules": [{ "name": "bin", "type": "binance" }],
				"multiEndpoint": { "enable": true },
				"routes": [{ "type": "binance", "moduleName": "bin", "path": "/binance/:symbols", "fetchFromModule": "{:symbols}" }]
			}"#,
			&[],
		);
		assert_eq!(
			parsed.config.multi_endpoint,
			MultiEndpoint {
				enable: true,
				path: "multi".into(),
				max_sub_requests: 20.0,
				concurrency: 5.0,
			}
		);
	}

	#[test]
	fn rejects_routes_colliding_with_the_multi_endpoint_path() {
		for path in ["/multi", "/multi/"] {
			assert_eq!(
				err(
					&format!(
						r#"{{
							"modules": [],
							"multiEndpoint": {{ "enable": true, "path": "multi" }},
							"routes": [{{ "path": "{path}", "method": ["GET"], "upstreamUrl": "https://example.com/multi" }}]
						}}"#
					),
					&[],
				),
				format!("Route {path} collides with multiEndpoint.path; rename the route or multiEndpoint.path")
			);
		}
	}
}

mod fast_only {
	use super::*;

	#[test]
	fn defaults_to_true_with_official_fast_clients() {
		let parsed = ok(r#"{ "routes": [{ "path": "/test", "upstreamUrl": "https://example.com/test" }] }"#, &[]);
		assert!(parsed.config.fast_only);
		assert_eq!(
			parsed.config.seda_fast,
			Some(SedaFastConfig {
				enable: true,
				allowed_clients: DEFAULT_FAST_ALLOWED_CLIENTS.iter().map(|c| c.to_string()).collect(),
				max_proof_age_ms: None,
			})
		);
	}

	#[test]
	fn rejects_fast_only_when_seda_fast_is_disabled() {
		assert_eq!(
			err(
				r#"{
					"fastOnly": true,
					"sedaFast": { "enable": false },
					"routes": [{ "path": "/test", "upstreamUrl": "https://example.com/test" }]
				}"#,
				&[],
			),
			"fastOnly requires sedaFast.enable to be true"
		);
	}

	#[test]
	fn keeps_an_explicit_allowed_clients_list() {
		let client = "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
		let parsed = ok(
			&format!(
				r#"{{
					"fastOnly": true,
					"sedaFast": {{ "enable": true, "allowedClients": ["{client}"] }},
					"routes": [{{ "path": "/test", "upstreamUrl": "https://example.com/test" }}]
				}}"#
			),
			&[],
		);
		assert_eq!(parsed.config.seda_fast.unwrap().allowed_clients, vec![client.to_string()]);
	}
}
