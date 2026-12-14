use secp256k1::{Message, PublicKey, SecretKey, SECP256K1};
use serde::Serialize;
use serde_json::json;
use sha3::{Digest, Keccak256};
use tokio::sync::OnceCell;

use crate::config::{base_config_without_environment, default_config, DataProxyOptions, DataProxyOptionsOverride, Environment};
use crate::data_proxy_registration::{self, ProxyConfig};
use crate::errors::{
    DataProxyError, FailedToDecodeProofError, FailedToDecodeSedaFastProofError, FailedToGetCometClientError,
    FailedToVerifyCoreProofError, InvalidPrivateKeyError,
};
use crate::js;
use crate::latest_core_contract_address::get_latest_core_contract_address;
use crate::proto_rpc_client::{default_http_client, CometClient, ProtobufRpcClient};
use crate::services::decode_seda_fast_proof::{decode_seda_fast_proof, DecodedSedaFastProof};
use crate::services::verify_core_proof::query_contract_smart;
use crate::services::verify_fast_proof::{verify_fast_proof, FastProofVerification};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedData {
    /// Hex encoded signature
    pub signature: String,

    /// Hex encoded public key
    pub public_key: String,

    /// Signature recover id
    pub rec_id: i32,

    /// Version of the signature
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedProof {
    pub public_key: Vec<u8>,
    pub dr_id: String,
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreProofVerification {
    pub is_valid: bool,
    /// `String(result.status)`
    pub status: String,
    /// `BigInt(result.block_height)` (saturated to the `i128` range).
    pub current_height: i128,
}

pub const VERSION: &str = "0.1.0";

#[derive(Debug)]
pub struct DataProxy {
    pub version: &'static str,
    /// Compressed secp256k1 public key (33 bytes).
    pub public_key: Vec<u8>,
    private_key: SecretKey,
    pub options: DataProxyOptions,
    pub environment: Option<Environment>,
    http: reqwest::Client,
    comet_client: OnceCell<CometClient>,
    core_contract_address: OnceCell<String>,
}

impl DataProxy {
    pub fn new(
        environment: Option<Environment>,
        options_override: DataProxyOptionsOverride,
    ) -> Result<DataProxy, InvalidPrivateKeyError> {
        let base_config = match environment {
            Some(environment) => default_config(environment),
            None => base_config_without_environment(),
        };
        let options = base_config.merged(options_override);

        // secp256k1 `publicKeyCreate(privateKey, true)`
        if options.private_key.len() != 32 {
            return Err(InvalidPrivateKeyError("Expected private key to be an Uint8Array with length 32".into()));
        }
        let private_key = SecretKey::from_slice(&options.private_key)
            .map_err(|_| InvalidPrivateKeyError("Private Key is invalid".into()))?;
        let public_key = PublicKey::from_secret_key(SECP256K1, &private_key).serialize().to_vec();

        let core_contract_address = match options.core_contract.as_deref() {
            Some(address) if !address.is_empty() => OnceCell::new_with(Some(address.to_string())),
            _ => OnceCell::new(),
        };

        Ok(DataProxy {
            version: VERSION,
            public_key,
            private_key,
            options,
            environment,
            http: default_http_client(),
            comet_client: OnceCell::new(),
            core_contract_address,
        })
    }

    pub fn public_key_hex(&self) -> String {
        hex::encode(&self.public_key)
    }

    async fn get_comet_client(&self) -> Result<CometClient, FailedToGetCometClientError> {
        self.comet_client
            .get_or_try_init(|| CometClient::connect_with(self.http.clone(), &self.options.rpc_url))
            .await
            .cloned()
            .map_err(FailedToGetCometClientError::new)
    }

    async fn get_protobuf_rpc_client(&self) -> Result<ProtobufRpcClient, FailedToGetCometClientError> {
        Ok(ProtobufRpcClient::new(self.get_comet_client().await?))
    }

    async fn get_core_contract_address(&self) -> Result<String, DataProxyError> {
        if let Some(address) = self.core_contract_address.get() {
            return Ok(address.clone());
        }

        let rpc_client = self.get_protobuf_rpc_client().await?;
        let address = self
            .core_contract_address
            .get_or_try_init(|| get_latest_core_contract_address(&rpc_client))
            .await?;
        Ok(address.clone())
    }

    /// Returns the data proxy registration for the public key of the data proxy instance. Returns an error
    /// if no registration is found.
    pub async fn get_data_proxy_registration(&self) -> Result<ProxyConfig, DataProxyError> {
        let rpc_client = self.get_protobuf_rpc_client().await?;

        Ok(data_proxy_registration::get_data_proxy_registration(&rpc_client, &self.public_key_hex()).await?)
    }

    /// Verifies if the executor is eligible or not
    /// proof is given by the executor through the header x-proof
    pub async fn verify(&self, proof: &str) -> Result<CoreProofVerification, DataProxyError> {
        let to_verify_error = |error: DataProxyError| match error {
            DataProxyError::VerifyCoreProof(_) | DataProxyError::Defect(_) => error,
            other => DataProxyError::VerifyCoreProof(FailedToVerifyCoreProofError::new(other.js_string())),
        };

        // Verify if eligible (right now is this one staked or not)
        let client = self
            .get_protobuf_rpc_client()
            .await
            .map_err(|e| to_verify_error(e.into()))?;
        let core_contract_address = self.get_core_contract_address().await.map_err(to_verify_error)?;

        let result = query_contract_smart(
            &client,
            &core_contract_address,
            &json!({ "get_executor_eligibility": { "data": proof } }),
        )
        .await
        .map_err(|e| DataProxyError::VerifyCoreProof(FailedToVerifyCoreProofError::new(e)))?;

        let status = js::get_property(&result, "status").map_err(DataProxyError::Defect)?;
        let is_valid = matches!(status, Some(serde_json::Value::String(s)) if s == "eligible");
        let status_string = js::value_to_js_string(status);
        let block_height = js::get_property(&result, "block_height").map_err(DataProxyError::Defect)?;
        let current_height = js::value_to_bigint(block_height).map_err(DataProxyError::Defect)?;

        Ok(CoreProofVerification {
            is_valid,
            status: status_string,
            current_height: current_height.to_i128_saturating(),
        })
    }

    /// Signs data and gives back a wrapped signed response
    pub fn sign_data(
        &self,
        request_url: &str,
        request_method: &str,
        request_body: &[u8],
        response_body: &[u8],
    ) -> SignedData {
        let (rec_id, signature) =
            self.hash_and_sign(&self.generate_message(request_url, request_method, request_body, response_body));

        SignedData {
            public_key: self.public_key_hex(),
            signature: hex::encode(signature),
            rec_id,
            version: self.version.to_string(),
        }
    }

    pub fn generate_message(
        &self,
        request_url: &str,
        request_method: &str,
        request_body: &[u8],
        response_body: &[u8],
    ) -> Vec<u8> {
        let mut message = Vec::with_capacity(128);
        message.extend_from_slice(&keccak256(request_url.as_bytes()));
        message.extend_from_slice(&keccak256(request_method.to_uppercase().as_bytes()));
        message.extend_from_slice(&keccak256(request_body));
        message.extend_from_slice(&keccak256(response_body));
        message
    }

    /// secp256k1 `ecdsaSign(keccak256(message), privateKey)` → `(recid, compact signature)`.
    pub fn hash_and_sign(&self, message: &[u8]) -> (i32, [u8; 64]) {
        let digest = Message::from_digest(keccak256(message));
        let (rec_id, signature) = SECP256K1
            .sign_ecdsa_recoverable(&digest, &self.private_key)
            .serialize_compact();
        (i32::from(rec_id), signature)
    }

    /// Decodes a proof string into a public key, drId and signature
    pub fn decode_proof(&self, proof: &str) -> Result<DecodedProof, FailedToDecodeProofError> {
        // The proof is a base64 encoded string
        let decoded = js::base64_decode_lenient(proof);

        // The proof is a string of the form `${publicKey.toString("hex")}:${drId}:${signature.toString("hex")}`;
        let text = String::from_utf8_lossy(&decoded);
        let mut parts = text.split(':');
        let public_key = parts.next().unwrap_or_default();
        let dr_id = parts.next();
        let signature = parts.next();

        match (dr_id, signature) {
            (Some(dr_id), Some(signature)) => Ok(DecodedProof {
                public_key: js::hex_decode_lenient(public_key),
                dr_id: dr_id.to_string(),
                signature: js::hex_decode_lenient(signature),
            }),
            // `Buffer.from(undefined, "hex")` throws.
            _ => Err(FailedToDecodeProofError::new(
                "TypeError [ERR_INVALID_ARG_TYPE]: The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received undefined",
            )),
        }
    }

    /// Decodes a seda fast proof string into a public key, unix timestamp and signature.
    /// This is usually in the header x-seda-fast-proof
    pub fn decode_seda_fast_proof(&self, proof: &str) -> Result<DecodedSedaFastProof, FailedToDecodeSedaFastProofError> {
        decode_seda_fast_proof(proof, self.options.chain_id.as_deref())
    }

    /// Verifies a SEDA Fast proof
    /// Also checks if the timestamp is not too old (So that proofs expire)
    pub fn verify_fast_proof(&self, proof: &DecodedSedaFastProof) -> FastProofVerification {
        verify_fast_proof(proof, self.options.fast_max_proof_age_ms, &self.options.fast_allowed_clients)
    }
}

fn keccak256(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}
