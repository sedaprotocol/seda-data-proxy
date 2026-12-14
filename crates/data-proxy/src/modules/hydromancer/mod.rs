pub mod asset_cache;
pub mod errors;
#[allow(clippy::module_inception)]
pub mod hydromancer;
pub mod rest_fallback;
pub mod ws_client;

#[cfg(test)]
mod hydromancer_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod ws_client_tests;
