//! Rust port of `workspace/data-proxy-sdk`.

pub mod config;
pub mod constants;
pub mod data_proxy;
pub mod data_proxy_registration;
pub mod errors;
mod js;
pub mod latest_core_contract_address;
mod proto;
pub mod proto_rpc_client;
pub mod services;
pub mod tls;

pub use config::{default_config, DataProxyOptions, DataProxyOptionsOverride, Environment};
pub use data_proxy::{CoreProofVerification, DataProxy, DecodedProof, SignedData, VERSION};
pub use data_proxy_registration::{Coin, FeeUpdate, ProxyConfig};
pub use errors::*;
pub use services::decode_seda_fast_proof::{decode_seda_fast_proof, DecodedSedaFastProof};
pub use services::verify_fast_proof::{FastProofStatus, FastProofVerification};
