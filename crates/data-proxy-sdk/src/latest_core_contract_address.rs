use crate::errors::FailedToGetCoreContractAddressError;
use crate::proto::Reader;
use crate::proto_rpc_client::ProtobufRpcClient;

const SERVICE: &str = "sedachain.wasm_storage.v1.Query";

/// `QueryCoreContractRegistryResponse.decode`: `{ address: string }` (field 1).
pub(crate) fn decode_core_contract_registry_response(buf: &[u8]) -> Result<String, String> {
    let mut address = String::new();
    let mut reader = Reader::new(buf);
    reader.decode_message(None, |r, tag| {
        if tag == 10 {
            address = r.string()?;
            return Ok(true);
        }
        Ok(false)
    })?;
    Ok(address)
}

pub async fn get_latest_core_contract_address(
    proto_rpc_client: &ProtobufRpcClient,
) -> Result<String, FailedToGetCoreContractAddressError> {
    // QueryCoreContractRegistryRequest has no fields.
    let response = proto_rpc_client
        .request(SERVICE, "CoreContractRegistry", &[])
        .await
        .map_err(FailedToGetCoreContractAddressError::new)?;

    decode_core_contract_registry_response(&response).map_err(FailedToGetCoreContractAddressError::new)
}
