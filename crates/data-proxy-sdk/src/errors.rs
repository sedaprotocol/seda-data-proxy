//! Ports of the Effect `Data.TaggedError` classes.
//!
//! `error` holds what the TS `error` field stringifies to (`${error}`): plain strings as-is, JS `Error`
//! objects as `"Name: message"` and tagged errors as `"Tag: message"`.

use std::fmt;

macro_rules! tagged_error {
    ($name:ident, $tag:literal, $prefix:literal) => {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name {
            pub error: String,
        }

        impl $name {
            pub const TAG: &'static str = $tag;

            pub fn new(error: impl Into<String>) -> Self {
                Self { error: error.into() }
            }

            /// The TS `_tag`.
            pub fn tag(&self) -> &'static str {
                Self::TAG
            }

            /// The TS `message`.
            pub fn message(&self) -> String {
                self.to_string()
            }

            /// `String(error)` / `${error}` in JS: `"<_tag>: <message>"`.
            pub fn js_string(&self) -> String {
                format!("{}: {}", Self::TAG, self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{}"), self.error)
            }
        }

        impl std::error::Error for $name {}
    };
}

tagged_error!(FailedToDecodeProofError, "FailedToDecodeProofError", "Failed to decode proof: ");
tagged_error!(
    FailedToDecodeSedaFastProofError,
    "FailedToDecodeSedaFastProofError",
    "Failed to decode SEDA Fast proof: "
);
tagged_error!(
    FailedToVerifyCoreProofError,
    "FailedToVerifyCoreProofError",
    "Failed to verify core proof: "
);
tagged_error!(
    FailedToGetCosmWasmClientError,
    "FailedToGetCosmWasmClientError",
    "Failed to get cosmwasm client: "
);
tagged_error!(
    FailedToGetCometClientError,
    "FailedToGetCometClientError",
    "Failed to get comet client: "
);
tagged_error!(
    FailedToGetCoreContractAddressError,
    "FailedToGetCoreContractAddressError",
    "Failed to get core contract address: "
);
tagged_error!(
    FailedToGetDataProxyRegistrationError,
    "FailedToGetDataProxyRegistrationError",
    "Failed to get data proxy registration: "
);

/// Union of everything the async `DataProxy` methods can fail with.
///
/// `Defect` is an uncaught JS exception thrown outside `Effect.tryPromise` (an Effect defect, not a typed
/// failure); it holds the thrown error stringified, e.g. `"TypeError: Cannot convert undefined to a BigInt"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataProxyError {
    DecodeProof(FailedToDecodeProofError),
    DecodeSedaFastProof(FailedToDecodeSedaFastProofError),
    VerifyCoreProof(FailedToVerifyCoreProofError),
    GetCosmWasmClient(FailedToGetCosmWasmClientError),
    GetCometClient(FailedToGetCometClientError),
    GetCoreContractAddress(FailedToGetCoreContractAddressError),
    GetDataProxyRegistration(FailedToGetDataProxyRegistrationError),
    Defect(String),
}

impl DataProxyError {
    /// The TS `_tag`; `None` for defects (plain JS errors have no tag).
    pub fn tag(&self) -> Option<&'static str> {
        Some(match self {
            DataProxyError::DecodeProof(e) => e.tag(),
            DataProxyError::DecodeSedaFastProof(e) => e.tag(),
            DataProxyError::VerifyCoreProof(e) => e.tag(),
            DataProxyError::GetCosmWasmClient(e) => e.tag(),
            DataProxyError::GetCometClient(e) => e.tag(),
            DataProxyError::GetCoreContractAddress(e) => e.tag(),
            DataProxyError::GetDataProxyRegistration(e) => e.tag(),
            DataProxyError::Defect(_) => return None,
        })
    }

    /// The `error` field of the tagged error (or the defect's string).
    pub fn error(&self) -> &str {
        match self {
            DataProxyError::DecodeProof(e) => &e.error,
            DataProxyError::DecodeSedaFastProof(e) => &e.error,
            DataProxyError::VerifyCoreProof(e) => &e.error,
            DataProxyError::GetCosmWasmClient(e) => &e.error,
            DataProxyError::GetCometClient(e) => &e.error,
            DataProxyError::GetCoreContractAddress(e) => &e.error,
            DataProxyError::GetDataProxyRegistration(e) => &e.error,
            DataProxyError::Defect(e) => e,
        }
    }

    /// `${error}` in JS.
    pub fn js_string(&self) -> String {
        match self {
            DataProxyError::DecodeProof(e) => e.js_string(),
            DataProxyError::DecodeSedaFastProof(e) => e.js_string(),
            DataProxyError::VerifyCoreProof(e) => e.js_string(),
            DataProxyError::GetCosmWasmClient(e) => e.js_string(),
            DataProxyError::GetCometClient(e) => e.js_string(),
            DataProxyError::GetCoreContractAddress(e) => e.js_string(),
            DataProxyError::GetDataProxyRegistration(e) => e.js_string(),
            DataProxyError::Defect(e) => e.clone(),
        }
    }
}

impl fmt::Display for DataProxyError {
    /// The TS `message` (for defects: the thrown error's string).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataProxyError::DecodeProof(e) => e.fmt(f),
            DataProxyError::DecodeSedaFastProof(e) => e.fmt(f),
            DataProxyError::VerifyCoreProof(e) => e.fmt(f),
            DataProxyError::GetCosmWasmClient(e) => e.fmt(f),
            DataProxyError::GetCometClient(e) => e.fmt(f),
            DataProxyError::GetCoreContractAddress(e) => e.fmt(f),
            DataProxyError::GetDataProxyRegistration(e) => e.fmt(f),
            DataProxyError::Defect(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for DataProxyError {}

macro_rules! from_error {
    ($variant:ident, $ty:ident) => {
        impl From<$ty> for DataProxyError {
            fn from(e: $ty) -> Self {
                DataProxyError::$variant(e)
            }
        }
    };
}

from_error!(DecodeProof, FailedToDecodeProofError);
from_error!(DecodeSedaFastProof, FailedToDecodeSedaFastProofError);
from_error!(VerifyCoreProof, FailedToVerifyCoreProofError);
from_error!(GetCosmWasmClient, FailedToGetCosmWasmClientError);
from_error!(GetCometClient, FailedToGetCometClientError);
from_error!(GetCoreContractAddress, FailedToGetCoreContractAddressError);
from_error!(GetDataProxyRegistration, FailedToGetDataProxyRegistrationError);

/// Thrown by the `DataProxy` constructor when `secp256k1.publicKeyCreate` rejects the private key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPrivateKeyError(pub String);

impl fmt::Display for InvalidPrivateKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidPrivateKeyError {}
