use serde_json::{Map, Value};

use crate::errors::FailedToGetDataProxyRegistrationError;
use crate::proto::{Reader, Writer};
use crate::proto_rpc_client::ProtobufRpcClient;

const SERVICE: &str = "sedachain.data_proxy.v1.Query";

/// `cosmos.base.v1beta1.Coin`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coin {
    pub denom: String,
    pub amount: String,
}

/// `sedachain.data_proxy.v1.FeeUpdate`
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeeUpdate {
    pub new_fee: Option<Coin>,
    pub update_height: i64,
}

/// `sedachain.data_proxy.v1.ProxyConfig` as decoded by ts-proto.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyConfig {
    pub payout_address: String,
    pub fee: Option<Coin>,
    pub memo: String,
    pub admin_address: String,
    pub fee_update: Option<FeeUpdate>,
}

impl Coin {
    fn decode(r: &mut Reader, length: usize) -> Result<Coin, String> {
        let mut message = Coin::default();
        r.decode_message(Some(length), |r, tag| match tag {
            10 => {
                message.denom = r.string()?;
                Ok(true)
            }
            18 => {
                message.amount = r.string()?;
                Ok(true)
            }
            _ => Ok(false),
        })?;
        Ok(message)
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("denom".into(), Value::String(self.denom.clone()));
        obj.insert("amount".into(), Value::String(self.amount.clone()));
        Value::Object(obj)
    }
}

impl FeeUpdate {
    fn decode(r: &mut Reader, length: usize) -> Result<FeeUpdate, String> {
        let mut message = FeeUpdate::default();
        r.decode_message(Some(length), |r, tag| match tag {
            10 => {
                message.new_fee = Some(r.embedded(Coin::decode)?);
                Ok(true)
            }
            16 => {
                message.update_height = r.int64()?;
                Ok(true)
            }
            _ => Ok(false),
        })?;
        Ok(message)
    }

    /// `updateHeight` is a JS `bigint` in the ts-proto object; it is emitted here as a decimal string
    /// (ts-proto's `toJSON` representation) since plain `JSON.stringify` cannot serialise it.
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        if let Some(fee) = &self.new_fee {
            obj.insert("newFee".into(), fee.to_json());
        }
        obj.insert("updateHeight".into(), Value::String(self.update_height.to_string()));
        Value::Object(obj)
    }
}

impl ProxyConfig {
    fn decode(r: &mut Reader, length: usize) -> Result<ProxyConfig, String> {
        let mut message = ProxyConfig::default();
        r.decode_message(Some(length), |r, tag| match tag {
            10 => {
                message.payout_address = r.string()?;
                Ok(true)
            }
            18 => {
                message.fee = Some(r.embedded(Coin::decode)?);
                Ok(true)
            }
            26 => {
                message.memo = r.string()?;
                Ok(true)
            }
            34 => {
                message.admin_address = r.string()?;
                Ok(true)
            }
            42 => {
                message.fee_update = Some(r.embedded(FeeUpdate::decode)?);
                Ok(true)
            }
            _ => Ok(false),
        })?;
        Ok(message)
    }

    /// The ts-proto object as `JSON.stringify` sees it: camelCase keys in field order, `undefined` messages
    /// omitted. See [`FeeUpdate::to_json`] for `updateHeight`.
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("payoutAddress".into(), Value::String(self.payout_address.clone()));
        if let Some(fee) = &self.fee {
            obj.insert("fee".into(), fee.to_json());
        }
        obj.insert("memo".into(), Value::String(self.memo.clone()));
        obj.insert("adminAddress".into(), Value::String(self.admin_address.clone()));
        if let Some(fee_update) = &self.fee_update {
            obj.insert("feeUpdate".into(), fee_update.to_json());
        }
        Value::Object(obj)
    }

    /// `JSON.stringify(config)` throws on the `bigint` `feeUpdate.updateHeight`; this is that error.
    pub fn json_stringify_error(&self) -> Option<&'static str> {
        self.fee_update
            .as_ref()
            .map(|_| "TypeError: Do not know how to serialize a BigInt")
    }
}

/// `QueryDataProxyConfigRequest.encode({ pubKey })`.
pub(crate) fn encode_query_data_proxy_config_request(pub_key: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    if !pub_key.is_empty() {
        writer.bytes_field(1, pub_key.as_bytes());
    }
    writer.finish()
}

/// `QueryDataProxyConfigResponse.decode`: `{ config?: ProxyConfig }` (field 1).
pub(crate) fn decode_query_data_proxy_config_response(buf: &[u8]) -> Result<Option<ProxyConfig>, String> {
    let mut config = None;
    let mut reader = Reader::new(buf);
    reader.decode_message(None, |r, tag| {
        if tag == 10 {
            config = Some(r.embedded(ProxyConfig::decode)?);
            return Ok(true);
        }
        Ok(false)
    })?;
    Ok(config)
}

pub async fn get_data_proxy_registration(
    proto_rpc_client: &ProtobufRpcClient,
    public_key_hex: &str,
) -> Result<ProxyConfig, FailedToGetDataProxyRegistrationError> {
    let not_found = || FailedToGetDataProxyRegistrationError::new(format!("No registration found for \"{public_key_hex}\""));

    let response = async {
        let data = proto_rpc_client
            .request(SERVICE, "DataProxyConfig", &encode_query_data_proxy_config_request(public_key_hex))
            .await?;
        decode_query_data_proxy_config_response(&data)
    }
    .await
    .map_err(|error| {
        if error.contains("not found") {
            not_found()
        } else {
            FailedToGetDataProxyRegistrationError::new(error)
        }
    })?;

    response.ok_or_else(not_found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode_config(config: &ProxyConfig) -> Vec<u8> {
        fn coin(c: &Coin) -> Vec<u8> {
            let mut w = Writer::new();
            w.bytes_field(1, c.denom.as_bytes());
            w.bytes_field(2, c.amount.as_bytes());
            w.finish()
        }
        let mut w = Writer::new();
        w.bytes_field(1, config.payout_address.as_bytes());
        if let Some(fee) = &config.fee {
            w.bytes_field(2, &coin(fee));
        }
        w.bytes_field(3, config.memo.as_bytes());
        w.bytes_field(4, config.admin_address.as_bytes());
        if let Some(update) = &config.fee_update {
            let mut fu = Writer::new();
            if let Some(new_fee) = &update.new_fee {
                fu.bytes_field(1, &coin(new_fee));
            }
            let mut buf = fu.finish();
            buf.push(16);
            let mut v = update.update_height as u64;
            while v >= 0x80 {
                buf.push((v as u8) | 0x80);
                v >>= 7;
            }
            buf.push(v as u8);
            w.bytes_field(5, &buf);
        }
        let mut outer = Writer::new();
        outer.bytes_field(1, &w.finish());
        outer.finish()
    }

    #[test]
    fn decodes_and_serialises_like_ts_proto() {
        let config = ProxyConfig {
            payout_address: "seda1payout".into(),
            fee: Some(Coin { denom: "aseda".into(), amount: "1000".into() }),
            memo: "memo".into(),
            admin_address: "seda1admin".into(),
            fee_update: None,
        };
        let decoded = decode_query_data_proxy_config_response(&encode_config(&config)).unwrap().unwrap();
        assert_eq!(decoded, config);
        assert_eq!(
            serde_json::to_string(&decoded.to_json()).unwrap(),
            r#"{"payoutAddress":"seda1payout","fee":{"denom":"aseda","amount":"1000"},"memo":"memo","adminAddress":"seda1admin"}"#
        );
        assert_eq!(decoded.json_stringify_error(), None);
    }

    #[test]
    fn fee_update_is_decoded() {
        let config = ProxyConfig {
            payout_address: "p".into(),
            fee: None,
            memo: String::new(),
            admin_address: "a".into(),
            fee_update: Some(FeeUpdate { new_fee: Some(Coin { denom: "aseda".into(), amount: "5".into() }), update_height: 1234 }),
        };
        let decoded = decode_query_data_proxy_config_response(&encode_config(&config)).unwrap().unwrap();
        assert_eq!(decoded, config);
        assert_eq!(
            decoded.to_json(),
            json!({"payoutAddress": "p", "memo": "", "adminAddress": "a", "feeUpdate": {"newFee": {"denom": "aseda", "amount": "5"}, "updateHeight": "1234"}})
        );
        assert_eq!(decoded.json_stringify_error(), Some("TypeError: Do not know how to serialize a BigInt"));
    }

    #[test]
    fn empty_response_has_no_config() {
        assert_eq!(decode_query_data_proxy_config_response(&[]).unwrap(), None);
    }

    #[test]
    fn request_encoding() {
        assert_eq!(encode_query_data_proxy_config_request("ab"), vec![10, 2, b'a', b'b']);
        assert!(encode_query_data_proxy_config_request("").is_empty());
    }
}
