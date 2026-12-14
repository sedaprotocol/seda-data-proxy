use serde_json::{json, Value};

use crate::errors::FailedToVerifyCoreProofError;
use crate::proto::{Reader, Writer};
use crate::proto_rpc_client::ProtobufRpcClient;

const SERVICE: &str = "cosmwasm.wasm.v1.Query";

/// `QuerySmartContractStateRequest.encode({ address, queryData })`.
pub(crate) fn encode_smart_contract_state_request(address: &str, query_data: &[u8]) -> Vec<u8> {
    let mut writer = Writer::new();
    if !address.is_empty() {
        writer.bytes_field(1, address.as_bytes());
    }
    if !query_data.is_empty() {
        writer.bytes_field(2, query_data);
    }
    writer.finish()
}

/// `QuerySmartContractStateResponse.decode`: `{ data: Uint8Array }` (field 1).
pub(crate) fn decode_smart_contract_state_response(buf: &[u8]) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let mut reader = Reader::new(buf);
    reader.decode_message(None, |r, tag| {
        if tag == 10 {
            data = r.bytes()?.to_vec();
            return Ok(true);
        }
        Ok(false)
    })?;
    Ok(data)
}

/// `CosmWasmClient.queryContractSmart(address, queryMsg)`; the error is the rejection stringified.
pub async fn query_contract_smart(
    proto_rpc_client: &ProtobufRpcClient,
    address: &str,
    query_msg: &Value,
) -> Result<Value, String> {
    let result = async {
        let query_data = serde_json::to_vec(query_msg).map_err(|e| format!("TypeError: {e}"))?;
        let response = proto_rpc_client
            .request(SERVICE, "SmartContractState", &encode_smart_contract_state_request(address, &query_data))
            .await?;
        let data = decode_smart_contract_state_response(&response)?;

        let text = std::str::from_utf8(&data).map_err(|_| {
            "Error: Could not UTF-8 decode smart query response from contract: TypeError [ERR_ENCODING_INVALID_ENCODED_DATA]: The encoded data was not valid for encoding utf-8".to_string()
        })?;
        // TextDecoder drops a leading BOM.
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        serde_json::from_str::<Value>(text)
            .map_err(|e| format!("Error: Could not JSON parse smart query response from contract: SyntaxError: {e}"))
    }
    .await;

    result.map_err(|error| {
        // cosmjs only rewrites `Error` instances whose message starts with "not found: contract".
        match error.strip_prefix("Error: ") {
            Some(message) if message.starts_with("not found: contract") => {
                format!("Error: No contract found at address \"{address}\"")
            }
            _ => error,
        }
    })
}

/// `verifyCoreProof(proof, cosmwasmClient, coreContractAddress)`: the raw eligibility query result.
pub async fn verify_core_proof(
    proof: &str,
    proto_rpc_client: &ProtobufRpcClient,
    core_contract_address: &str,
) -> Result<Value, FailedToVerifyCoreProofError> {
    query_contract_smart(
        proto_rpc_client,
        core_contract_address,
        &json!({ "get_executor_eligibility": { "data": proof } }),
    )
    .await
    .map_err(FailedToVerifyCoreProofError::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_round_trip() {
        let encoded = encode_smart_contract_state_request("seda1abc", br#"{"a":1}"#);
        assert_eq!(&encoded[..2], &[10, 8]);
        assert_eq!(&encoded[10..12], &[18, 7]);
        assert_eq!(decode_smart_contract_state_response(&encoded).unwrap(), b"seda1abc");
        assert!(encode_smart_contract_state_request("", &[]).is_empty());
    }
}
